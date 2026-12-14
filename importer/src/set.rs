use crate::{decode, model::Design};
use std::collections::BTreeSet;
use std::io::{Cursor, Read};
use zip::ZipArchive;

pub const MAX_BYTES: usize = 48 * 1024 * 1024;
const MAX_INPUTS: usize = 64;

fn zip_error(error: impl std::fmt::Display) -> String {
    format!("Ошибка чтения набора ZIP. {error}")
}

// Windows ZIPs in the SprutCAM examples use OEM Russian names without the UTF-8 flag.
fn zip_name(raw: &[u8]) -> String {
    if let Ok(name) = std::str::from_utf8(raw) {
        return name.to_owned();
    }
    const OEM: &str = "АБВГДЕЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯабвгдежзийклмноп░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀рстуфхцчшщъыьэюяЁёЄєЇїЎў°∙·√№¤■ ";
    let high: Vec<char> = OEM.chars().collect();
    raw.iter()
        .map(|&ch| {
            if ch < 128 {
                ch as char
            } else {
                high[(ch - 128) as usize]
            }
        })
        .collect()
}

// Read only OSD members, without writing any files or interpreting the archive's paths.
// Flat output cannot represent different files with the same basename. Never drop one.
pub fn read(
    bytes: &[u8],
    split: bool,
    folder: &str,
    mut cancelled: impl FnMut() -> bool,
) -> Result<Vec<Design>, String> {
    if bytes.len() > MAX_BYTES {
        return Err("Размер ZIP превышает 48 МиБ.".into());
    }
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(zip_error)?;
    if archive.len() > 10_000 {
        return Err("Слишком много записей в ZIP.".into());
    }
    let mut models = Vec::new();
    let mut files = BTreeSet::new();
    let mut bodies = BTreeSet::new();
    let mut room = 96 * 1024 * 1024u64;
    let folder = folder.replace('\\', "/");
    let folder = folder.trim_matches('/');

    for i in 0..archive.len() {
        if cancelled() {
            return Err("Импорт отменён.".into());
        }
        let entry = archive.by_index_data(i).map_err(zip_error)?;
        let raw = entry.name_raw();
        if !raw
            .last_chunk::<4>()
            .is_some_and(|s| s.eq_ignore_ascii_case(b".osd"))
        {
            continue;
        }
        let path = zip_name(raw).replace('\\', "/");
        if !folder.is_empty() && path.rsplit_once('/').map(|(dir, _)| dir) != Some(folder) {
            continue;
        }
        let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
        if entry.enclosed_name().is_none()
            || path.split(['/', '\\']).any(|s| s == "..")
            || name.len() == 4
            || name
                .chars()
                .any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
        {
            return Err(format!("Недопустимое имя файла в ZIP. {path}"));
        }
        let name = name.to_owned();
        if !files.insert(name.to_uppercase()) {
            return Err(format!(
                "Повторяется имя «{name}». Укажите папку внутри ZIP или переименуйте один файл."
            ));
        }
        if files.len() > MAX_INPUTS {
            return Err(format!(
                "Разделите набор на части до {MAX_INPUTS} файлов OSD."
            ));
        }
        let mut f = archive.by_index(i).map_err(zip_error)?;
        let size = f.size();
        if size > room {
            return Err("Общий размер OSD в наборе превышает 96 МиБ.".into());
        }
        let mut data = Vec::new();
        data.try_reserve_exact(size as usize)
            .map_err(|_| "Недостаточно памяти для импорта набора.")?;
        data.resize(size as usize, 0);
        f.read_exact(&mut data)
            .map_err(|e| format!("{name}. {e}"))?;
        if f.read(&mut [0u8; 1]).map_err(zip_error)? != 0 {
            return Err(format!("Неверный размер {name}."));
        }
        room -= size;
        let model = decode::decode(&data).map_err(|e| format!("{name}. {e}"))?;
        let mut design = Design::from_model(&name, model, split);
        for part in &mut design.parts {
            let original = part.name.clone();
            let mut n = 1;
            while !bodies.insert(part.name.to_uppercase()) {
                n += 1;
                part.name = format!("{original} ({n})");
            }
        }
        models.push(design);
    }
    if models.is_empty() {
        return Err("В ZIP нет файлов OSD.".into());
    }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    fn pack(paths: &[&str]) -> Vec<u8> {
        let mut a = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for &path in paths {
            a.start_file(path, SimpleFileOptions::default()).unwrap();
            a.write_all(include_bytes!("../package/tests/Bracket.osd"))
                .unwrap();
        }
        a.finish().unwrap().into_inner()
    }
    #[test]
    fn legacy_zip_and_folder_selection() {
        assert_eq!(zip_name(b"\x91\xe2\xae\xab.osd"), "Стол.osd");
        let bytes = pack(&["a/X.osd", "b/X.osd"]);
        assert_eq!(read(&bytes, true, "a", || false).unwrap().len(), 1);
    }
    #[test]
    fn separate_identical_geometry() {
        let bytes = pack(&["a/А.OSD", "b/Б.osd", "images.png"]);
        let items = read(&bytes, true, "", || false).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].file, "А.OSD");
        assert_eq!(items[1].file, "Б.osd");
        assert!(read(&bytes, true, "", || true).is_err());
    }
    #[test]
    fn reject_ambiguous_names_and_empty() {
        for names in [
            vec!["a/X.osd", "b/x.OSD"],
            vec!["foo.xml"],
            vec!["../bad.osd"],
        ] {
            assert!(read(&pack(&names), true, "", || false).is_err());
        }
    }
}
