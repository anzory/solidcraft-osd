use crate::{
    archive::Archive,
    osd::{self, Mesh, Selection},
    scene::{BodyPlan, Options, Placement, osd_stem},
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const MAX_STEM_UNITS: usize = 255 - 4;

pub struct Batch<'a> {
    archive: Archive,
    names: Names,
    sources: BTreeMap<usize, Source<'a>>,
    pub files: usize,
    pub skipped: usize,
    pub snaps: [usize; 3],
}

struct Source<'a> {
    name: String,
    remaining: usize,
    meshes: MeshSet<'a>,
}

impl<'a> Batch<'a> {
    pub fn new(plan: &[BodyPlan<'a>]) -> Self {
        let mut sources = BTreeMap::new();
        for placement in plan.iter().flat_map(|body| &body.placements) {
            if let Some(name) = placement.source_file {
                let (_, count) = sources.entry(placement.instance).or_insert((name, 0));
                *count += 1;
            }
        }

        // Reserve original filenames before using any suffixes or native body names.
        let mut names = Names::default();
        let mut assigned = BTreeMap::new();
        let mut conflicts = Vec::new();
        for (instance, (name, remaining)) in sources {
            let (stem, extension) = name.rsplit_once('.').unwrap();
            let stem = sanitize_stem(stem);
            let name = format!("{stem}.{extension}");
            if names.used.insert(name.to_uppercase()) {
                assigned.insert(
                    instance,
                    Source {
                        name,
                        remaining,
                        meshes: MeshSet::default(),
                    },
                );
            } else {
                conflicts.push((instance, stem, extension, remaining));
            }
        }
        for (instance, stem, extension, remaining) in conflicts {
            assigned.insert(
                instance,
                Source {
                    name: names.unique(&stem, extension),
                    remaining,
                    meshes: MeshSet::default(),
                },
            );
        }
        let mut archive = Archive::new();
        let chunks = plan
            .iter()
            .filter(|body| chunk_name(body.name).is_some())
            .map(|b| b.placements.len())
            .sum();
        archive.prepare(chunks);
        Self {
            archive,

            names,
            sources: assigned,
            files: 0,
            skipped: 0,
            snaps: [0; 3],
        }
    }

    pub fn push(
        &mut self,
        body: &'a str,
        placement: &Placement<'_>,
        mesh: Mesh,
        options: &Options,
    ) -> Result<(), String> {
        if let Some(source) = self.sources.get_mut(&placement.instance) {
            source.meshes.push(body, placement, mesh)?;
            source.remaining -= 1;
            if source.remaining == 0 {
                let source = self.sources.remove(&placement.instance).unwrap();
                self.write(&source.name, &source.meshes.finish()?, options)?;
            }
        } else {
            let stem = sanitize_stem(osd_stem(body).unwrap_or(body).trim_end_matches(['.', ' ']));
            let name = self.names.unique(&stem, "osd");
            self.write(&name, &[mesh], options)?;
        }
        Ok(())
    }

    fn write(&mut self, name: &str, meshes: &[Mesh], options: &Options) -> Result<(), String> {
        let out = osd::encode(
            meshes,
            options.signature == "The CAM",
            options.edge_angle,
            options.snaps,
        )
        .map_err(|e| format!("Файл «{name}». {e}"))?;
        self.archive.add(name, &out.bytes)?;
        self.files += 1;
        self.skipped += out.skipped;
        for (total, n) in self.snaps.iter_mut().zip(out.snaps) {
            *total += n;
        }
        Ok(())
    }

    pub fn finish(self) -> Result<Vec<u8>, String> {
        self.archive.finish()
    }
}

#[derive(Default)]
pub struct MeshSet<'a> {
    meshes: Vec<Option<Mesh>>,
    chunks: BTreeMap<(usize, &'a str), Vec<Chunk>>,
}

struct Chunk {
    index: usize,
    number: usize,
    total: usize,
}

const MESH_MEMORY: &str = "Недостаточно памяти для сборки сетки OSD.";

impl<'a> MeshSet<'a> {
    pub fn push(
        &mut self,
        body: &'a str,
        placement: &Placement<'_>,
        mesh: Mesh,
    ) -> Result<(), String> {
        if let Some((base, number, total)) = placement.source_file.and_then(|_| chunk_name(body)) {
            let group = self.chunks.entry((placement.instance, base)).or_default();
            group.try_reserve(1).map_err(|_| MESH_MEMORY)?;
            group.push(Chunk {
                index: self.meshes.len(),
                number,
                total,
            });
        }
        self.meshes.try_reserve(1).map_err(|_| MESH_MEMORY)?;
        self.meshes.push(Some(mesh));
        Ok(())
    }

    pub fn finish(mut self) -> Result<Vec<Mesh>, String> {
        for group in self.chunks.values_mut() {
            if group.len() < 2 {
                continue;
            }
            group.sort_unstable_by_key(|chunk| chunk.number);
            if !group
                .iter()
                .enumerate()
                .all(|(i, chunk)| chunk.number == i + 1 && chunk.total == group.len())
            {
                continue;
            }
            let target = group.iter().map(|chunk| chunk.index).min().unwrap();
            let meshes = group
                .iter()
                .map(|chunk| self.meshes[chunk.index].take().unwrap());
            self.meshes[target] = Some(stitch(meshes)?);
        }
        Ok(self.meshes.into_iter().flatten().collect())
    }
}

// Complete the largest inputs first, before other archive members occupy memory.
pub fn by_size(plan: &mut [BodyPlan<'_>]) {
    plan.sort_by_cached_key(|body| {
        std::cmp::Reverse(chunk_name(body.name).map_or(0, |(_, _, total)| total))
    });
}

fn chunk_name(name: &str) -> Option<(&str, usize, usize)> {
    let (base, suffix) = name.strip_suffix(']')?.rsplit_once(" [OSD ")?;
    let (number, total) = suffix.split_once('/')?;
    if base.is_empty()
        || number.len() != 4
        || total.len() != 4
        || !number
            .bytes()
            .chain(total.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let number = number.parse().ok()?;
    let total = total.parse().ok()?;
    (total > 1 && (1..=total).contains(&number)).then_some((base, number, total))
}

fn stitch(mut meshes: impl Iterator<Item = Mesh>) -> Result<Mesh, String> {
    let mut joined = meshes.next().unwrap();
    joined.snaps = match joined.snaps {
        Selection::Chunk(records) if !records.is_empty() => Selection::Ready(records),
        _ => Selection::Derive,
    };
    let mut lookup = HashMap::new();
    let mut remap = Vec::new();
    lookup
        .try_reserve(joined.positions.len())
        .map_err(|_| MESH_MEMORY)?;
    remap
        .try_reserve(joined.positions.len())
        .map_err(|_| MESH_MEMORY)?;
    let mut count = 0;
    for i in 0..joined.positions.len() {
        let p = normalized(joined.positions[i]);
        let key = p.map(f64::to_bits);
        let index = u32::try_from(count).map_err(|_| "Слишком много вершин OSD.")?;
        let existing = *lookup.entry(key).or_insert(index);
        if existing == index {
            joined.positions[count] = p;
            count += 1;
        }
        remap.push(existing);
    }
    joined.positions.truncate(count);
    remap_triangles(&mut joined.triangles, &remap)?;

    for mesh in meshes {
        if !matches!(mesh.snaps, Selection::Chunk(ref records) if records.is_empty()) {
            joined.snaps = Selection::Derive;
        }
        remap.clear();
        remap
            .try_reserve(mesh.positions.len())
            .map_err(|_| MESH_MEMORY)?;
        for p in mesh.positions {
            let p = normalized(p);
            let key = p.map(f64::to_bits);
            let index = if let Some(&index) = lookup.get(&key) {
                index
            } else {
                let index = u32::try_from(joined.positions.len())
                    .map_err(|_| "Слишком много вершин OSD.")?;
                lookup.try_reserve(1).map_err(|_| MESH_MEMORY)?;
                joined.positions.try_reserve(1).map_err(|_| MESH_MEMORY)?;
                lookup.insert(key, index);
                joined.positions.push(p);
                index
            };
            remap.push(index);
        }
        let mut triangles = mesh.triangles;
        remap_triangles(&mut triangles, &remap)?;
        joined
            .triangles
            .try_reserve(triangles.len())
            .map_err(|_| MESH_MEMORY)?;
        joined.triangles.append(&mut triangles);
    }
    Ok(joined)
}

fn normalized(point: [f64; 3]) -> [f64; 3] {
    point.map(|x| if x == 0.0 { 0.0 } else { x })
}

fn remap_triangles(triangles: &mut [[u32; 3]], remap: &[u32]) -> Result<(), String> {
    for index in triangles.iter_mut().flatten() {
        *index = *remap
            .get(*index as usize)
            .ok_or("Индекс вершины выходит за границы сетки")?;
    }
    Ok(())
}

#[derive(Default)]
struct Names {
    used: BTreeSet<String>,
    next_suffix: BTreeMap<String, usize>,
}

impl Names {
    fn unique(&mut self, stem: &str, extension: &str) -> String {
        let name = format!("{stem}.{extension}");
        let key = name.to_uppercase();
        if self.used.insert(key.clone()) {
            return name;
        }
        let suffix = self.next_suffix.entry(key).or_insert(2);
        loop {
            let prefix = truncate_stem(stem, MAX_STEM_UNITS - 1 - suffix.to_string().len());
            let name = format!("{prefix}_{suffix}.{extension}");
            *suffix += 1;
            if self.used.insert(name.to_uppercase()) {
                return name;
            }
        }
    }
}

fn truncate_stem(stem: &str, max_len: usize) -> &str {
    let mut len = 0;
    for (index, c) in stem.char_indices() {
        len += c.len_utf16();
        if len > max_len {
            return &stem[..index];
        }
    }
    stem
}

fn sanitize_stem(stem: &str) -> String {
    let mut stem: String = stem
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    if stem.is_empty() {
        stem.push_str("Body");
    }
    stem.truncate(truncate_stem(&stem, MAX_STEM_UNITS).len());
    let first = stem
        .split('.')
        .next()
        .unwrap()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let reserved = matches!(
        first.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || first
        .strip_prefix("COM")
        .or_else(|| first.strip_prefix("LPT"))
        .is_some_and(|n| {
            matches!(
                n,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    if reserved {
        stem.insert(0, '_');
    }
    truncate_stem(&stem, MAX_STEM_UNITS).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{Scene, place};

    fn half(points: [[f64; 3]; 3]) -> Mesh {
        Mesh {
            snaps: Selection::Derive,
            positions: points.to_vec(),
            triangles: vec![[0, 1, 2]],
            color: [0.; 3],
        }
    }

    fn placement(instance: usize, source_file: Option<&str>) -> Placement<'_> {
        Placement {
            matrix: [[0.; 4]; 4],
            instance,
            source_file,
        }
    }

    #[test]
    fn saved_snaps_require_every_chunk_to_match() {
        use crate::snap::Snap;
        let piece = |snaps| Mesh {
            snaps,
            ..half([[0., 0., 0.], [1., 0., 0.], [1., 1., 0.]])
        };
        let first = || piece(Selection::Chunk(vec![Snap::Point([0.; 3], [0., 0., 1.])]));
        let joined = |second| stitch([first(), piece(second)].into_iter()).unwrap();
        assert!(
            matches!(joined(Selection::Chunk(vec![])).snaps, Selection::Ready(r) if r.len() == 1)
        );
        assert!(matches!(joined(Selection::Derive).snaps, Selection::Derive));
        assert!(matches!(
            joined(Selection::Ready(vec![])).snaps,
            Selection::Derive
        ));
        let partial = osd::encode(&[first()], false, 30., true).unwrap();
        assert_eq!(partial.snaps, [1, 3, 0]);
    }

    #[test]
    fn stitches_planar_chunks_in_triangle_order_without_a_diagonal() {
        let placed = placement(7, Some("0001_Рама.osd"));
        let mut meshes = MeshSet::default();
        meshes
            .push(
                "Рама [OSD 0002/0002]",
                &placed,
                half([[-0., 0., 0.], [1., 1., 0.], [0., 1., 0.]]),
            )
            .unwrap();
        meshes
            .push(
                "Рама [OSD 0001/0002]",
                &placed,
                half([[0., 0., 0.], [1., 0., 0.], [1., 1., 0.]]),
            )
            .unwrap();

        let meshes = meshes.finish().unwrap();
        assert_eq!(meshes.len(), 1);
        assert_eq!(meshes[0].positions.len(), 4);
        assert_eq!(meshes[0].triangles, [[0, 1, 2], [0, 2, 3]]);
        let out = osd::encode(&meshes, false, 30., true).unwrap();
        assert_eq!((out.triangles, out.edges), (2, 4));
    }

    #[test]
    fn stitches_only_complete_groups_from_one_source_occurrence() {
        let mut meshes = MeshSet::default();
        for (name, placed) in [
            ("Frame [OSD 0001/0002]", placement(1, Some("Frame.osd"))),
            ("Frame [OSD 0002/0002]", placement(2, Some("Frame.osd"))),
            ("Other [OSD 0002/0002]", placement(1, Some("Frame.osd"))),
            ("Other [OSD 0001/0002]", placement(1, None)),
            ("Loose [OSD 0001/0002]", placement(3, None)),
            ("Loose [OSD 0002/0002]", placement(3, None)),
            (
                "Duplicate [OSD 0001/0002]",
                placement(4, Some("Duplicate.osd")),
            ),
            (
                "Duplicate [OSD 0001/0002]",
                placement(4, Some("Duplicate.osd")),
            ),
            ("Regular", placement(1, Some("Frame.osd"))),
        ] {
            meshes
                .push(
                    name,
                    &placed,
                    half([[0., 0., 0.], [1., 0., 0.], [1., 1., 0.]]),
                )
                .unwrap();
        }
        let meshes = meshes.finish().unwrap();
        assert_eq!(meshes.len(), 9);
        let out = osd::encode(&meshes, false, 30., true).unwrap();
        assert_eq!((out.triangles, out.edges), (9, 27));
    }

    #[test]
    fn native_filenames_are_safe_and_case_insensitively_unique() {
        let mut names = Names::default();
        for (body, expected) in [
            ("Стол", "Стол.osd"),
            ("СТОЛ", "СТОЛ_2.osd"),
            ("Стол", "Стол_3.osd"),
            ("COM¹.part", "_COM¹.part.osd"),
            ("LPT9", "_LPT9.osd"),
            ("под/каталог:тело*", "под_каталог_тело_.osd"),
        ] {
            assert_eq!(names.unique(&sanitize_stem(body), "osd"), expected);
        }
        let long = sanitize_stem(&"🙂".repeat(150));
        assert!(names.unique(&long, "osd").encode_utf16().count() <= 255);
        assert!(names.unique(&long, "osd").encode_utf16().count() <= 255);
    }

    #[test]
    fn imported_components_keep_names_and_group_only_bodies_in_one_occurrence() {
        let scene: Scene = serde_json::from_str(r#"{"pending_moves":[],"components":[
          {"id":0,"name":"root","bodies":["0001_Стол","Bracket","bracket"],"occurrences":[]},
          {"id":1,"name":"0001_Стол.osd","bodies":["detail A","detail B"],"occurrences":[{"parent":0},{"parent":0,"transform":[[1,0,0,0],[0,1,0,0],[0,0,1,0],[100,0,0,1]]}]},
          {"id":2,"name":"0001_Стол_2.osd","bodies":["detail C"],"occurrences":[{"parent":0}]},
          {"id":3,"name":"repeated","bodies":["Pin"],"occurrences":[{"parent":0},{"parent":0}]}
        ]}"#).unwrap();
        let options = Options::default();
        let mut plan = scene.plan(&options).unwrap();
        by_size(&mut plan);
        let mut batch = Batch::new(&plan);
        for body in scene.plan(&options).unwrap() {
            let origin = if body.name == "detail B" { 10. } else { 0. };
            for placement in &body.placements {
                let mesh = Mesh {
                    snaps: Selection::Derive,
                    positions: [[origin, 0., 0.], [origin + 1., 0., 0.], [origin, 1., 0.]]
                        .map(|p| place(&placement.matrix, p))
                        .to_vec(),
                    triangles: vec![[0, 1, 2]],
                    color: [0.; 3],
                };
                batch.push(body.name, placement, mesh, &options).unwrap();
            }
        }
        assert_eq!(batch.files, 8);
        let zip = batch.finish().unwrap();
        let mut files = BTreeMap::new();
        let mut rest = zip.as_slice();
        while rest.starts_with(b"PK\x03\x04") {
            let name_len = u16::from_le_bytes(rest[26..28].try_into().unwrap()) as usize;
            let file_len = u32::from_le_bytes(rest[18..22].try_into().unwrap()) as usize;
            let name = std::str::from_utf8(&rest[30..30 + name_len]).unwrap();
            let osd = &rest[30 + name_len..30 + name_len + file_len];
            let xmin = f64::from_le_bytes(osd[106..114].try_into().unwrap());
            let xmax = f64::from_le_bytes(osd[130..138].try_into().unwrap());
            assert!(files.insert(name, (xmin, xmax)).is_none());
            rest = &rest[30 + name_len + file_len..];
        }
        assert_eq!(
            files,
            BTreeMap::from([
                ("0001_Стол.osd", (0., 11.)),
                ("0001_Стол_2.osd", (0., 1.)),
                ("0001_Стол_3.osd", (100., 111.)),
                ("0001_Стол_4.osd", (0., 1.)),
                ("Bracket.osd", (0., 1.)),
                ("Pin.osd", (0., 1.)),
                ("Pin_2.osd", (0., 1.)),
                ("bracket_2.osd", (0., 1.)),
            ])
        );
    }
}
