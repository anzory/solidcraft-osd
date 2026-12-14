use crate::{
    decode::Model,
    snap::{SNAP_LIMIT, SavedSnaps, Snap, fingerprint},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    pub solid: bool,
    pub folder: String,
    pub partition: bool,
    pub tolerance: f64,
    pub split: bool,
    pub repair: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            solid: true,
            folder: String::new(),
            partition: true,
            tolerance: 0.05,
            split: true,
            repair: false,
        }
    }
}

#[derive(Serialize)]
pub struct Part {
    pub name: String,
    pub positions: Vec<f64>,
    pub triangles: Vec<u32>,
}

// model.mesh transfers one body at a time. Partition by contiguous triangles
// so the exporter can restore their exact order and omit artificial seam lines.
impl Part {
    fn fingerprint(&self) -> String {
        let positions = self.positions.as_chunks::<3>().0;
        fingerprint(
            self.triangles
                .as_chunks::<3>()
                .0
                .iter()
                .map(|t| t.map(|i| positions[i as usize])),
        )
    }

    fn partition(self, out: &mut Vec<Part>) -> bool {
        const MAX_POINTS: usize = 8192;
        const MAX_FACES: usize = 16_384;
        if self.positions.len() <= 3 * MAX_POINTS && self.triangles.len() <= 3 * MAX_FACES {
            out.push(self);
            return false;
        }
        let start = out.len();
        let mut map = vec![u32::MAX; self.positions.len() / 3];
        let mut used = Vec::new();
        let mut faces = self.triangles.as_chunks::<3>().0.iter().peekable();
        while faces.peek().is_some() {
            let mut part = Part {
                name: String::new(),
                positions: Vec::new(),
                triangles: Vec::new(),
            };
            while let Some(face) = faces.peek() {
                if part.triangles.len() >= 3 * MAX_FACES || used.len() + 3 > MAX_POINTS {
                    break;
                }
                for &id in *face {
                    let ix = id as usize;
                    if map[ix] == u32::MAX {
                        map[ix] = used.len() as u32;
                        used.push(ix);
                        part.positions
                            .extend_from_slice(&self.positions[ix * 3..ix * 3 + 3]);
                    }
                    part.triangles.push(map[ix]);
                }
                faces.next();
            }
            for ix in used.drain(..) {
                map[ix] = u32::MAX;
            }
            out.push(part);
        }
        let count = out.len() - start;
        for (i, part) in out[start..].iter_mut().enumerate() {
            part.name = format!("{} [OSD {:04}/{count:04}]", self.name, i + 1);
        }
        true
    }
}

pub struct Design {
    pub partitioned: bool,
    pub file: String,
    pub name: String,
    pub parts: Vec<Part>,
    pub color: Option<[u8; 3]>,
    pub colors: usize,
    pub skipped: usize,
    pub triangles: usize,
    pub snaps_read: usize,
    pub arcs_adjusted: usize,
    pub snaps: Vec<Snap>,
    snap_groups: Vec<usize>,
    chunk_counts: Vec<usize>,
}

// An OpenGL draw call can describe a single face, a strip or a complete body.
// Only treat separate calls as bodies if every one has closed oriented edges.
fn closed(triangles: &[[u32; 3]]) -> bool {
    if triangles.len() < 4 {
        return false;
    }
    let mut edges = Vec::with_capacity(triangles.len() * 3);
    for &[a, b, c] in triangles {
        for (u, v) in [(a, b), (b, c), (c, a)] {
            edges.push((u.min(v), u.max(v), u < v));
        }
    }
    edges.sort_unstable();
    edges
        .chunk_by(|a, b| a.0 == b.0 && a.1 == b.1)
        .all(|e| e.len() == 2 && e[0].2 != e[1].2)
}

impl Design {
    pub fn from_model(file: &str, m: Model, split: bool) -> Self {
        let stem = file.rsplit_once('.').map_or(file, |(name, _)| name);
        let name = if stem.trim().is_empty() {
            "OSD".to_string()
        } else {
            stem.chars().take(100).collect()
        };
        let triangles = m.triangles.len();
        let mut parts = Vec::new();
        let ranges = || {
            std::iter::once(0)
                .chain(m.groups.iter().copied())
                .zip(m.groups.iter().copied())
                .map(|(i, j)| &m.triangles[i..j])
        };
        if split && m.groups.len() > 1 && ranges().all(closed) {
            let mut ids = vec![u32::MAX; m.positions.len()];
            for (i, faces) in ranges().enumerate() {
                let mut part = Part {
                    name: format!("{name} {}", i + 1),
                    positions: Vec::new(),
                    triangles: Vec::with_capacity(faces.len() * 3),
                };
                for &index in faces.as_flattened() {
                    let new = &mut ids[index as usize];
                    if *new == u32::MAX {
                        *new = (part.positions.len() / 3) as u32;
                        part.positions.extend(m.positions[index as usize]);
                    }
                    part.triangles.push(*new);
                }
                for &index in faces.as_flattened() {
                    ids[index as usize] = u32::MAX;
                }
                parts.push(part);
            }
        } else {
            parts.push(Part {
                name: name.clone(),
                positions: m.positions.into_flattened(),
                triangles: m.triangles.into_flattened(),
            });
        }
        Self {
            partitioned: false,
            file: file.into(),
            name,
            parts,
            color: m.color,
            colors: m.colors,
            skipped: m.skipped,
            triangles,
            snaps_read: m.snaps_read,
            arcs_adjusted: m.arcs_adjusted,
            snaps: m.snaps,
            snap_groups: m.snap_groups,
            chunk_counts: Vec::new(),
        }
    }

    pub fn prepare_export(&mut self) {
        let original = std::mem::take(&mut self.parts);
        for part in original {
            let start = self.parts.len();
            self.partitioned |= part.partition(&mut self.parts);
            self.chunk_counts.push(self.parts.len() - start);
        }
    }

    pub fn convertible(&self, repair: bool) -> bool {
        !self.partitioned
            && self.parts.iter().all(|p| {
                let (triangles, _) = p.triangles.as_chunks::<3>();
                // Keep large meshes intact for selective reduction in the host.
                triangles.len() <= 16_384 && (repair || closed(triangles))
            })
    }

    pub fn bytes(&self, convert: bool, opts: &Options) -> Result<Vec<u8>, String> {
        let mut bytes = Vec::new();
        document(&mut bytes, &self.name, &[(self, convert)], opts, false)?;
        Ok(bytes)
    }

    pub fn verified(&self, measure: &Value, tolerance: f64) -> bool {
        let Some(bodies) = measure["bodies"].as_array() else {
            return false;
        };
        if bodies.len() != self.parts.len() {
            return false;
        }
        let by_name: BTreeMap<_, _> = bodies
            .iter()
            .filter_map(|b| Some((b["name"].as_str()?, b)))
            .collect();
        self.parts.iter().all(|part| {
            let Some(b) = by_name.get(part.name.as_str()) else {
                return false;
            };
            if b["closed"] != true
                || b["kernel"]["shells"] != 1
                || b["measured_by"] == "mesh"
                || b["volume_mm3"].as_f64().unwrap_or(0.) <= 0.
            {
                return false;
            }
            let mut min = [f64::INFINITY; 3];
            let mut max = [f64::NEG_INFINITY; 3];
            for v in part.positions.as_chunks::<3>().0 {
                for i in 0..3 {
                    min[i] = min[i].min(v[i]);
                    max[i] = max[i].max(v[i]);
                }
            }
            [("min", min), ("max", max)].iter().all(|(key, corner)| {
                (0..3).all(|i| {
                    b["bbox"][key][i]
                        .as_f64()
                        .is_some_and(|v| (v - corner[i]).abs() <= tolerance + 1e-6)
                })
            })
        })
    }
}

pub struct SnapSource<'a> {
    part: &'a Part,
    pub records: &'a [Snap],
    chunk: bool,
}

pub fn snap_sources<'a>(models: &[(&'a Design, bool)]) -> BTreeMap<&'a str, SnapSource<'a>> {
    let mut sources = BTreeMap::new();
    let mut count = 0;
    for &(model, convert) in models {
        if convert || model.snaps.is_empty() {
            continue;
        }
        let groups = if model.partitioned {
            model.chunk_counts.len()
        } else {
            model.parts.len()
        };
        // A multi-body stream can only be split unambiguously when each
        // closed triangle group is followed by its own selection records.
        if groups > 1
            && (model.snap_groups.len() != model.snaps.len()
                || !model
                    .snap_groups
                    .chunk_by(|a, b| a == b)
                    .map(|g| g[0])
                    .eq(1..=groups))
        {
            continue;
        }
        count += model.snaps.len();
        if count > SNAP_LIMIT {
            return BTreeMap::new();
        }
        let mut start = 0;
        let mut parts = model.parts.iter();
        for i in 0..groups {
            let end = if groups == 1 {
                model.snaps.len()
            } else {
                model.snap_groups.partition_point(|&g| g <= i + 1)
            };
            // The first chunk stores the group's records. All other chunks
            // must still match their own geometry before these can be reused.
            let count = model.chunk_counts.get(i).copied().unwrap_or(1);
            for (j, part) in parts.by_ref().take(count).enumerate() {
                let records = if j == 0 {
                    &model.snaps[start..end]
                } else {
                    &[]
                };
                sources.insert(
                    part.name.as_str(),
                    SnapSource {
                        part,
                        records,
                        chunk: count > 1,
                    },
                );
            }
            start = end;
        }
    }
    sources
}

// A source OSD is the unit of exchange. Its groups may produce multiple solids,
// but must remain in one component when the user saves and reopens the assembly.
pub fn document(
    writer: impl std::io::Write,
    name: &str,
    models: &[(&Design, bool)],
    opts: &Options,
    assembly: bool,
) -> Result<(), String> {
    #[derive(Serialize)]
    struct Import<'a> {
        id: usize,
        name: String,
        suppressed: bool,
        body_names: Vec<&'a str>,
        #[serde(rename = "type")]
        kind: &'static str,
        file: String,
        meshes: &'a [Part],
        #[serde(skip_serializing_if = "Option::is_none")]
        component: Option<usize>,
    }
    #[derive(Serialize)]
    #[serde(untagged)]
    enum Feature<'a> {
        Import(Import<'a>),
        Convert(Value),
    }
    #[derive(Serialize)]
    struct Metadata<'a> {
        solidcraft_osd_snaps: BTreeMap<&'a str, SavedSnaps>,
    }
    #[derive(Serialize)]
    struct Document<'a> {
        format: &'static str,
        name: &'a str,
        units: &'static str,
        params: [u32; 0],
        features: Vec<Feature<'a>>,
        next_id: usize,
        components: Vec<Value>,
        occurrences: Vec<Value>,
        next_component_color_index: usize,
        appearances: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        metadata: Option<Metadata<'a>>,
    }
    let mut features = Vec::new();
    let mut appearances = BTreeMap::new();
    let mut components = Vec::new();
    let mut occurrences = Vec::new();
    let mut id = 1;
    let mut param = 0;
    for (index, &(model, convert)) in models.iter().enumerate() {
        let file = &model.file;
        let component = if assembly {
            components
                .push(json!({"id":id,"name":file,"parent":0,"identification_color_index":index}));
            occurrences.push(json!({"id":id+1,"parent":0,"component":id,"grounded":false,
                "name":format!("{file}:1"),"transform":[[1,0,0,0],[0,1,0,0],[0,0,1,0],[0,0,0,1]]}));
            id += 2;
            Some(id - 2)
        } else {
            None
        };
        features.push(Feature::Import(Import {
            id,
            name: format!("OSD{}", index + 1),
            suppressed: false,
            component,
            body_names: model.parts.iter().map(|p| p.name.as_str()).collect(),
            kind: "mesh_import",
            file: file.clone(),
            meshes: &model.parts,
        }));
        id += 1;
        for part in &model.parts {
            if let Some(color) = model.color {
                appearances.insert(
                    &part.name,
                    json!({"name":"OSD","color":color,"opacity":1.0}),
                );
            }
            if convert {
                param += 1;
                let mut feature = json!({"id":id,"type":"mesh_convert","name":format!("ConvertMesh{param}"),
                    "body_names":[part.name],"body":part.name,"suppressed":false,
                    "param_names":[format!("d{param}")],"tolerance":format!("{} mm",opts.tolerance),"repair":opts.repair});
                if let Some(c) = component {
                    feature["component"] = json!(c);
                }
                features.push(Feature::Convert(feature));
                id += 1;
            }
        }
    }
    let solidcraft_osd_snaps: BTreeMap<_, _> = snap_sources(models)
        .into_iter()
        .map(
            |(
                name,
                SnapSource {
                    part,
                    records,
                    chunk,
                },
            )| {
                (
                    name,
                    SavedSnaps {
                        fingerprint: part.fingerprint(),
                        records: records.to_vec(),
                        chunk,
                    },
                )
            },
        )
        .collect();
    let metadata = (!solidcraft_osd_snaps.is_empty()).then_some(Metadata {
        solidcraft_osd_snaps,
    });
    serde_json::to_writer(
        writer,
        &Document {
            format: "solidcraft/89",
            name,
            units: "mm",
            params: [],
            features,
            next_id: id,
            next_component_color_index: components.len(),
            components,
            occurrences,
            appearances: json!({"bodies":appearances}),
            metadata,
        },
    )
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(file: &str, count: usize) -> Design {
        Design::from_model(
            file,
            Model {
                positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
                triangles: vec![[2, 0, 1]],
                snaps_read: count,
                snaps: vec![Snap::Point([0., 0., 0.], [0., 0., 1.]); count],
                ..Model::default()
            },
            false,
        )
    }

    #[test]
    fn metadata_preserves_original_mesh_snaps_and_hashes_triangle_order() {
        let mut design = source("Body.osd", 1);
        design.prepare_export();
        let opts = Options::default();
        let read = |design: &Design, convert| {
            serde_json::from_slice::<Value>(&design.bytes(convert, &opts).unwrap()).unwrap()
        };
        let doc = read(&design, false);
        let saved: SavedSnaps =
            serde_json::from_value(doc["metadata"]["solidcraft_osd_snaps"]["Body"].clone())
                .unwrap();
        assert_eq!(design.snaps_read, 1);
        assert_eq!(design.arcs_adjusted, 0);
        assert_eq!(saved.records, design.snaps);
        assert_eq!(
            saved.fingerprint,
            fingerprint([[[0., 1., 0.], [0., 0., 0.], [1., 0., 0.]]].into_iter())
        );
        assert!(read(&design, true).get("metadata").is_none());
        assert!(!saved.chunk);
        design.parts.push(Part {
            name: "Second".into(),
            positions: Vec::new(),
            triangles: Vec::new(),
        });
        assert!(read(&design, false).get("metadata").is_none());
    }

    #[test]
    fn document_limit_drops_complete_snap_sets() {
        let first = source("First.osd", SNAP_LIMIT);
        let second = source("Second.osd", 1);
        assert_eq!(snap_sources(&[(&first, false)]).len(), 1);
        assert!(snap_sources(&[(&first, false), (&second, false)]).is_empty());
        assert_eq!(snap_sources(&[(&first, true), (&second, false)]).len(), 1);
    }

    #[test]
    fn partition_preserves_order_and_winding() {
        let n = 18_000;
        let part = Part {
            name: "X".into(),
            positions: (0..n * 3).map(|p| p as f64).collect(),
            triangles: (0..n).collect(),
        };
        let mut out = Vec::new();
        assert!(part.partition(&mut out));
        assert_eq!(out.len(), 3);
        assert_eq!(out[2].name, "X [OSD 0003/0003]");
        let mut next = 0;
        for p in out {
            assert!(p.positions.len() <= 3 * 8192 && p.triangles.len() <= 3 * 16384);
            for &idx in &p.triangles {
                assert_eq!(p.positions[idx as usize * 3], (next * 3) as f64);
                next += 1;
            }
        }
        assert_eq!(next, n);
    }

    #[test]
    fn edges_must_have_opposite_partners() {
        let mut t = [[0, 1, 2], [0, 2, 3], [0, 3, 1], [1, 3, 2]];
        assert!(closed(&t));
        assert!(!closed(&t[1..]));
        t[0].swap(1, 2);
        assert!(!closed(&t));
    }
    #[test]
    fn separate_body_groups() {
        let source = include_bytes!("../../examples/MachineMaker/MiniMill/Images/0002_Saddle.osd");
        for (split, count) in [(false, 1), (true, 3)] {
            let mut d =
                Design::from_model("Салазки.osd", crate::decode::decode(source).unwrap(), split);
            d.prepare_export();
            assert!(!d.partitioned);
            assert_eq!(d.parts.len(), count);
            assert_eq!(d.triangles, 36);
            assert!(d.convertible(false));
            let json: Value =
                serde_json::from_slice(&d.bytes(true, &Options::default()).unwrap()).unwrap();
            assert_eq!(json["features"].as_array().unwrap().len(), count + 1);
            assert_eq!(
                json["features"][0]["meshes"].as_array().unwrap().len(),
                count
            );
            assert_eq!(d.colors, 1);
            assert_eq!(d.skipped, 0);
            assert!(!d.verified(&json, 0.05));
            let opts = Options::default();
            assert!(opts.solid && opts.split && opts.tolerance > 0.);
        }
    }
}
