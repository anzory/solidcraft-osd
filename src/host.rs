use crate::{
    batch::{Batch, MeshSet},
    cad::{self, Edges, Faces},
    osd::{self, Mesh, Selection},
    scene::{Options, Scene, place, validate_single},
    snap::SavedSnaps,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::collections::BTreeMap;

wit_bindgen::generate!({path:"wit",world:"exporter-plugin"});
use craft::plugin::{
    commands, control, log,
    types::{FieldFailure, PluginError},
};
use exports::craft::plugin::formats_provider::Guest;

fn invalid(field: &str, reason: impl Into<String>) -> PluginError {
    PluginError::InvalidInput(FieldFailure {
        field: field.into(),
        reason: reason.into(),
    })
}

fn read<T: DeserializeOwned>(command: &str, args: Value) -> Result<T, PluginError> {
    let reply = commands::run(command, &args.to_string())?;
    serde_json::from_str(&reply).map_err(|e| {
        invalid(
            command,
            format!("Не удалось прочитать ответ SolidCraft. {e}"),
        )
    })
}

#[derive(Deserialize)]
struct Geometry {
    body: String,
    frame: String,
    component: u64,
    positions: Vec<[f64; 3]>,
    triangles: Vec<[u32; 3]>,
}

#[derive(Deserialize, Default)]
struct Info {
    metadata: Option<Metadata>,
}

#[derive(Deserialize)]
struct Metadata {
    solidcraft_osd_snaps: Option<BTreeMap<String, SavedSnaps>>,
}

// A large CAD body may exceed the command response limit. Keep the mesh
// export usable in that case, but propagate cancellation and access errors.
fn optional<T: DeserializeOwned>(id: &str, args: Value) -> Result<Option<T>, PluginError> {
    match read(id, args) {
        Ok(data) => Ok(Some(data)),
        Err(
            PluginError::CommandFailed(_)
            | PluginError::LimitExceeded(_)
            | PluginError::InvalidInput(_),
        ) => {
            log::log(
                log::Level::Warn,
                &format!("Не удалось прочитать {id}. Привязки будут рассчитаны по сетке."),
            );
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

fn selection_geometry(
    geo: &Geometry,
    scene: &Scene,
    info: &mut Option<Info>,
) -> Result<Selection, PluginError> {
    let args = json!({"body":geo.body});
    let Some(faces) = optional::<Faces>("model.faces", args.clone())? else {
        return Ok(Selection::Derive);
    };
    if faces.has_topology() {
        let Some(world) = scene.first_world(geo.component) else {
            return Ok(Selection::Derive);
        };
        let Some(edges) = optional::<Edges>("model.edges", args)? else {
            return Ok(Selection::Derive);
        };
        let snaps = cad::from_cad(&faces, &edges, &world, &geo.positions, &geo.triangles)
            .map_err(PluginError::LimitExceeded)?;
        return Ok(Selection::Ready(snaps));
    }
    // Only an unchanged mesh can reuse source OSD records. A solid,
    // including one made by converting an imported mesh, uses its current CAD.
    if info.is_none() {
        *info = Some(
            optional("document.inspect", json!({"timeline":false,"bodies":false}))?
                .unwrap_or_default(),
        );
    }
    let saved = info
        .as_mut()
        .and_then(|i| i.metadata.as_mut())
        .and_then(|m| m.solidcraft_osd_snaps.as_mut())
        .and_then(|s| s.remove(&geo.body));
    if let Some(saved) = saved
        && saved.matches(&geo.positions, &geo.triangles)
    {
        return Ok(if saved.chunk {
            Selection::Chunk(saved.records)
        } else {
            Selection::Ready(saved.records)
        });
    }
    Ok(Selection::Derive)
}

fn log_snaps([points, lines, arcs]: [usize; 3]) {
    log::log(
        log::Level::Info,
        &format!(
            "Привязки MachineMaker | точек — {points}, отрезков — {lines}, дуг и окружностей — {arcs}."
        ),
    );
}

struct Exporter;

impl Guest for Exporter {
    fn export_file(slot: String, options: String) -> Result<Vec<u8>, PluginError> {
        let batch = match slot.as_str() {
            "write" => false,
            "batch" => true,
            _ => return Err(invalid("slot", "Неизвестный формат экспорта.")),
        };
        let options: Options =
            serde_json::from_str(&options).map_err(|e| invalid("options", e.to_string()))?;
        if batch && options.combine {
            return Err(invalid(
                "combine",
                "Объединение тел доступно только для экспорта в один OSD.",
            ));
        }
        let color = options.rgb().map_err(|e| invalid("color", e))?;
        let scene: Scene = read("component.list", json!({"compact":true,"bodies":true}))?;
        let mut plan = scene.plan(&options).map_err(|e| invalid("options", e))?;
        let mut meshes = MeshSet::default();
        if batch {
            crate::batch::by_size(&mut plan);
        } else {
            validate_single(&plan, options.combine).map_err(|e| invalid("options", e))?;
        }
        let mut batch = batch.then(|| Batch::new(&plan));
        let mut info = None;
        for (i, body) in plan.iter().enumerate() {
            if control::cancelled() {
                return Err(PluginError::Cancelled);
            }
            control::progress(0.7 * i as f32 / plan.len() as f32, body.name);
            let args = json!({"body": body.name, "tolerance": options.tolerance});
            let geo: Geometry = read("model.mesh", args).map_err(|e| match e {
                PluginError::CommandFailed(mut err) => {
                    err.reason = format!(
                        "Тело «{}». {} Если сетка слишком велика, увеличьте допуск или разделите тело.",
                        body.name, err.reason
                    );
                    PluginError::CommandFailed(err)
                }
                other => other,
            })?;
            if geo.body != body.name
                || geo.frame != "component-local-mm"
                || geo.component != body.owner
            {
                return Err(invalid(
                    "body",
                    format!(
                        "Не удалось проверить систему координат тела «{}».",
                        body.name
                    ),
                ));
            }
            let snaps = if options.snaps {
                selection_geometry(&geo, &scene, &mut info)?
            } else {
                Selection::Derive
            };
            let memory = |_| {
                PluginError::LimitExceeded(
                    "Недостаточно памяти. Экспортируйте узлы по отдельности.".into(),
                )
            };
            for placement in &body.placements {
                if control::cancelled() {
                    return Err(PluginError::Cancelled);
                }
                let mut positions = Vec::new();
                positions
                    .try_reserve_exact(geo.positions.len())
                    .map_err(memory)?;
                positions.extend(geo.positions.iter().map(|&v| place(&placement.matrix, v)));
                let mut triangles = Vec::new();
                triangles
                    .try_reserve_exact(geo.triangles.len())
                    .map_err(memory)?;
                triangles.extend_from_slice(&geo.triangles);
                let placed_snaps =
                    if let Selection::Ready(records) | Selection::Chunk(records) = &snaps {
                        let mut placed = Vec::new();
                        placed.try_reserve_exact(records.len()).map_err(memory)?;
                        placed.extend(records.iter().map(|&s| cad::placed(s, &placement.matrix)));
                        if matches!(snaps, Selection::Chunk(_)) {
                            Selection::Chunk(placed)
                        } else {
                            Selection::Ready(placed)
                        }
                    } else {
                        Selection::Derive
                    };
                let mesh = Mesh {
                    positions,
                    triangles,
                    color,
                    snaps: placed_snaps,
                };
                if let Some(batch) = batch.as_mut() {
                    batch
                        .push(body.name, placement, mesh, &options)
                        .map_err(|e| invalid("batch", e))?;
                } else {
                    meshes
                        .push(body.name, placement, mesh)
                        .map_err(|e| invalid("mesh", e))?;
                }
            }
        }
        if control::cancelled() {
            return Err(PluginError::Cancelled);
        }
        if let Some(batch) = batch {
            control::progress(0.75, "Запись набора OSD");
            let files = batch.files;
            let skipped = batch.skipped;
            if options.snaps {
                log_snaps(batch.snaps);
            }
            let archive = batch.finish().map_err(|e| invalid("batch", e))?;
            if control::cancelled() {
                return Err(PluginError::Cancelled);
            }
            log::log(log::Level::Info, &format!("Записано файлов OSD: {files}."));
            if skipped > 0 {
                log::log(
                    log::Level::Warn,
                    &format!("Вырожденных треугольников пропущено — {skipped}."),
                );
            }
            control::progress(1.0, "Готово");
            return Ok(archive);
        }
        control::progress(0.75, "Запись треугольников и контуров OSD");
        let meshes = meshes.finish().map_err(|e| invalid("mesh", e))?;
        let out = osd::encode(
            &meshes,
            options.signature == "The CAM",
            options.edge_angle,
            options.snaps,
        )
        .map_err(|e| invalid("mesh", e))?;
        if options.snaps {
            log_snaps(out.snaps);
        }
        if control::cancelled() {
            return Err(PluginError::Cancelled);
        }
        log::log(
            log::Level::Info,
            &format!(
                "OSD 2.00 | {} тел | {} треугольников | {} рёбер | габариты от {:?} до {:?} мм",
                meshes.len(),
                out.triangles,
                out.edges,
                out.min,
                out.max
            ),
        );
        if out.skipped > 0 {
            log::log(
                log::Level::Warn,
                &format!(
                    "Пропущено вырожденных треугольников после округления до f32 — {}.",
                    out.skipped
                ),
            );
        }
        control::progress(1.0, "Готово");
        Ok(out.bytes)
    }
}
export!(Exporter);
