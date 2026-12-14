use crate::{
    decode,
    model::{Design, Options, document, snap_sources},
    set,
};
use serde_json::{Value, json};
wit_bindgen::generate!({path:"../wit",world:"importer-plugin"});
use craft::plugin::{
    control, design, evaluate, source,
    types::{FieldFailure, PluginError},
};
use exports::craft::plugin::importer::Guest;
const CHUNK: usize = 1 << 20;
struct Importer;

fn invalid(reason: impl ToString) -> PluginError {
    PluginError::InvalidInput(FieldFailure {
        field: "file".into(),
        reason: reason.to_string(),
    })
}
fn running() -> Result<(), PluginError> {
    if control::cancelled() {
        Err(PluginError::Cancelled)
    } else {
        Ok(())
    }
}

fn validate(doc: &[u8], model: &Design, tolerance: f64) -> Result<bool, PluginError> {
    for chunk in doc.chunks(CHUNK) {
        running()?;
        evaluate::stage(chunk)?;
    }
    let readout = evaluate::run("inspect.measure", "{}");
    evaluate::reset();
    running()?;
    match readout {
        Ok(text) => Ok(model.verified(
            &serde_json::from_str::<Value>(&text).map_err(invalid)?,
            tolerance,
        )),
        Err(PluginError::CommandFailed(_) | PluginError::InvalidInput(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

// Send the document incrementally to avoid holding another copy of large sets in Wasm.
#[derive(Default)]
struct Output(Option<PluginError>);
impl std::io::Write for Output {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        for chunk in data.chunks(CHUNK) {
            if let Err(e) = running().and_then(|_| design::write(chunk)) {
                self.0 = Some(e);
                return Err(std::io::Error::other("Ошибка записи документа SolidCraft."));
            }
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Guest for Importer {
    fn import_file(
        entry: String,
        file: source::FileInfo,
        options: String,
    ) -> Result<String, PluginError> {
        let batch = entry == "batch";
        if !batch && entry != "open" {
            return Err(invalid("Неизвестный режим импорта."));
        }
        let opts: Options = serde_json::from_str(&options).map_err(invalid)?;
        if !(0.001..=10.).contains(&opts.tolerance) {
            return Err(invalid("Допуск должен быть от 0,001 до 10 мм."));
        }
        if batch && file.size > set::MAX_BYTES as u64 {
            return Err(PluginError::Unsupported(
                "Размер ZIP превышает 48 МиБ.".into(),
            ));
        }
        if file.size > decode::FILE_LIMIT as u64 {
            return Err(PluginError::Unsupported(
                "Размер OSD превышает 128 МиБ.".into(),
            ));
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(file.size as usize)
            .map_err(|_| PluginError::LimitExceeded("Недостаточно памяти для файла OSD.".into()))?;
        while bytes.len() < file.size as usize {
            running()?;
            let n = CHUNK.min(file.size as usize - bytes.len());
            let chunk = source::read("", bytes.len() as u64, n as u32)?;
            if chunk.is_empty() || chunk.len() > n {
                return Err(invalid("Файл OSD прочитан не полностью."));
            }
            bytes.extend_from_slice(&chunk);
        }
        control::progress(0.15, "Чтение геометрии OSD");
        let mut models = if batch {
            let result = set::read(&bytes, opts.split, &opts.folder, control::cancelled);
            running()?;
            result.map_err(invalid)?
        } else {
            vec![Design::from_model(
                &file.name,
                decode::decode(&bytes).map_err(invalid)?,
                opts.split,
            )]
        };
        drop(bytes);
        let mut items = Vec::new();
        if opts.partition {
            for model in &mut models {
                model.prepare_export();
                if model.partitioned {
                    items.push(json!({"severity":"info","code":"mesh_partition","subject":model.file,
                        "title":"Крупная сетка разделена внутри компонента",
                        "message":"Треугольники сохранены. Для записи в исходный OSD оставьте имена частей и компонента без изменений."}));
                }
            }
        }
        let mut prepared = Vec::new();
        let mut converted = 0;
        let mut triangles = 0;
        let mut bodies = 0;
        let mut skipped = 0;
        let mut colors = 0;
        for (index, model) in models.iter().enumerate() {
            running()?;
            control::progress(
                0.20 + 0.65 * (index as f32) / (models.len() as f32),
                &model.file,
            );
            // Validate files separately: a broken shell in one must not degrade the rest.
            let solid = if opts.solid && model.convertible(opts.repair) {
                validate(
                    &model.bytes(true, &opts).map_err(invalid)?,
                    model,
                    opts.tolerance,
                )?
            } else {
                false
            };
            converted += usize::from(solid);
            triangles += model.triangles;
            bodies += model.parts.len();
            skipped += model.skipped;
            colors += model.colors;
            prepared.push((model, solid));
            if solid && opts.repair {
                items.push(json!({"severity":"info","code":"mesh_repair","subject":model.file,
                "title":"Включено исправление сетки","message":"Проверьте отверстия и границы. Восстановление могло изменить геометрию."}));
            }
            if opts.solid && !solid && !model.partitioned {
                items.push(json!({"severity":"degraded","code":"mesh_fallback","subject":model.file,
                "title":"Сохранена сетка",
                "message":"Сетка открыта, велика или не прошла проверку преобразования в замкнутое тело. Сохранены исходные треугольники."}));
            }
            if model.colors > 1 {
                items.push(json!({"severity":"info","code":"main_color","subject":model.file,
                "title":"Основной цвет","message":"Использован наиболее частый цвет треугольников без разбивки по граням."}));
            }
            if model.skipped > 0 {
                items.push(json!({"severity":"info","code":"degenerate","subject":model.file,
                "title":"Вырожденные треугольники","message":format!("Пропущено треугольников нулевой площади — {}.",model.skipped)}));
            }
        }
        let snap_sources = snap_sources(&prepared);
        let mut details = Vec::new();
        for &(model, solid) in &prepared {
            let saved: usize = model
                .parts
                .iter()
                .filter_map(|part| snap_sources.get(part.name.as_str()))
                .map(|source| source.records.len())
                .sum();
            details.push(
                json!({"file":model.file,"bodies":model.parts.len(),"solid":solid,
                "triangles":model.triangles,"snaps_read":model.snaps_read,"snaps_saved":saved,
                "arcs_adjusted":if saved > 0 { model.arcs_adjusted } else { 0 }}),
            );
            if saved > 0 && model.arcs_adjusted > 0 {
                items.push(json!({"severity":"info","code":"osd_arc_rounding","subject":model.file,
                    "title":"Уточнены концы дуг привязки",
                    "message":format!("Для {} дуг концы спроецированы на окружность в пределах 0,003 мм. Сетка сохранена без этой поправки.",model.arcs_adjusted)}));
            }
            if solid && model.snaps_read > 0 {
                items.push(json!({"severity":"info","code":"cad_snaps_regenerated","subject":model.file,
                    "title":"Привязки твёрдого тела",
                    "message":"При включённой опции «Привязки MachineMaker» экспортёр построит привязки по текущей геометрии твёрдого тела."}));
            } else if saved < model.snaps_read {
                items.push(json!({"severity":"degraded","code":"osd_snaps_lost","subject":model.file,
                    "title":"Потеря исходных привязок OSD",
                    "message":format!("Из {} прочитанных привязок в документ сохранено {}.",model.snaps_read,saved)}));
            }
        }
        let count = models.len();
        let report = json!({
            "summary":format!("Импортировано файлов OSD — {count}. Преобразовано в твёрдые тела — {converted}. Остались сетками — {}.",count-converted),
            "items":items,
            "details":{"solid":converted==count,"bodies":bodies,"triangles":triangles,"skipped":skipped,"colors":colors,"sources":details}
        });
        let name = if batch {
            file.name.rsplit_once('.').map_or("OSD", |(name, _)| name)
        } else {
            &models[0].name
        };
        use std::io::Write;
        control::progress(0.9, "Создание модели SolidCraft");
        let mut output = std::io::BufWriter::with_capacity(CHUNK, Output::default());
        let assembly = batch || models[0].parts.len() > 1;
        let result = document(&mut output, name, &prepared, &opts, assembly)
            .and_then(|_| output.flush().map_err(|e| e.to_string()));
        let (sink, _) = output.into_parts();
        if let Some(e) = sink.0 {
            return Err(e);
        }
        result.map_err(invalid)?;
        Ok(report.to_string())
    }
}
export!(Importer);
