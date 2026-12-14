use crate::{
    batch::{Batch, MeshSet},
    osd::{self, Mesh},
    scene::{Options, Scene, place, validate_single},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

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
                let mesh = Mesh {
                    positions,
                    triangles,
                    color,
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
        let out = osd::encode(&meshes, options.signature == "The CAM", options.edge_angle)
            .map_err(|e| invalid("mesh", e))?;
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
