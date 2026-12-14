use std::collections::BTreeSet;

const MAX_FILES: usize = 10_000;
const MAX_ARCHIVE_SIZE: u64 = u32::MAX as u64 - 1;
const UTF8: u16 = 1 << 11;
const DOS_DATE: u16 = 0x0021; // 1980-01-01
const LOCAL_HEADER_SIZE: usize = 30;
const CENTRAL_HEADER_SIZE: usize = 46;
const END_RECORD_SIZE: usize = 22;
const SIZE_ERROR: &str = "Архив превышает допустимый размер ZIP32";
const MEMORY_ERROR: &str = "Недостаточно памяти для записи ZIP-архива";

pub struct Archive {
    bytes: Vec<u8>,
    directory: Vec<u8>,
    paths: BTreeSet<String>,
}

impl Archive {
    pub fn new() -> Self {
        Self {
            bytes: Vec::new(),
            directory: Vec::new(),
            paths: BTreeSet::new(),
        }
    }

    pub fn prepare(&mut self, mesh_chunks: usize) {
        // One contiguous result is required by the host. A capped estimate avoids
        // repeated multi-megabyte reallocations as more large meshes arrive.
        let estimate = mesh_chunks.saturating_mul(388 * 1024).min(48 * 1024 * 1024);
        let _ = self.bytes.try_reserve_exact(estimate);
    }

    pub fn add(&mut self, path: &str, data: &[u8]) -> Result<(), String> {
        let name = path.as_bytes();
        let name_len = u16::try_from(name.len()).map_err(|_| "Слишком длинное имя файла ZIP")?;
        if !path.split('/').all(valid_component) {
            return Err(format!("Недопустимый путь в ZIP-архиве: {path}"));
        }
        if self.paths.len() == MAX_FILES {
            return Err(format!("В ZIP-архиве допускается до {MAX_FILES} файлов"));
        }

        let key = path.to_uppercase();
        let prefix = format!("{key}/");
        if self.paths.contains(&key)
            || key
                .match_indices('/')
                .any(|(i, _)| self.paths.contains(&key[..i]))
            || self
                .paths
                .range(prefix.clone()..)
                .next()
                .is_some_and(|p| p.starts_with(&prefix))
        {
            return Err(format!("Конфликт имён файлов в ZIP-архиве: {path}"));
        }

        let size = u32::try_from(data.len()).map_err(|_| SIZE_ERROR)?;
        let crc = crc32fast::hash(data);
        let method = if data.len() >= 256 * 1024 { 8 } else { 0 };
        let local_offset = self.bytes.len() as u32;
        let local_added = LOCAL_HEADER_SIZE + name.len();
        let central_added = CENTRAL_HEADER_SIZE + name.len();
        let total = u64::from(local_offset)
            + local_added as u64
            + u64::from(size)
            + self.directory.len() as u64
            + central_added as u64
            + END_RECORD_SIZE as u64;
        if total > MAX_ARCHIVE_SIZE || total > isize::MAX as u64 {
            return Err(SIZE_ERROR.to_owned());
        }
        self.directory
            .try_reserve(central_added)
            .map_err(|_| MEMORY_ERROR)?;
        let extra = if method == 0 {
            data.len()
        } else {
            data.len() / 5
        };
        self.bytes
            .try_reserve_exact(
                local_added + extra + self.directory.len() + central_added + END_RECORD_SIZE,
            )
            .map_err(|_| MEMORY_ERROR)?;
        put32(&mut self.bytes, 0x04034b50);
        write_entry(&mut self.bytes, crc, size, 0, method, name_len);
        self.bytes.extend_from_slice(name);
        let start = self.bytes.len();
        if method == 8 {
            // Compress straight into the result, without holding a second copy.
            use std::io::Write;
            let mut writer =
                flate2::write::DeflateEncoder::new(&mut self.bytes, flate2::Compression::new(4));
            writer.write_all(data).map_err(|e| e.to_string())?;
            writer.finish().map_err(|e| e.to_string())?;
        } else {
            self.bytes.extend_from_slice(data);
        }
        let packed = u32::try_from(self.bytes.len() - start).map_err(|_| SIZE_ERROR)?;
        let offset = local_offset as usize + 18;
        self.bytes[offset..offset + 4].copy_from_slice(&packed.to_le_bytes());
        self.bytes
            .try_reserve_exact(self.directory.len() + central_added + END_RECORD_SIZE)
            .map_err(|_| MEMORY_ERROR)?;
        put32(&mut self.directory, 0x02014b50);
        put16(&mut self.directory, 20); // ZIP version 2.0, MS-DOS
        write_entry(&mut self.directory, crc, size, packed, method, name_len);
        put16(&mut self.directory, 0); // Comment length
        put16(&mut self.directory, 0); // Disk number
        put16(&mut self.directory, 0); // Internal attributes
        put32(&mut self.directory, 0); // External attributes
        put32(&mut self.directory, local_offset);
        self.directory.extend_from_slice(name);
        self.paths.insert(key);
        Ok(())
    }

    pub fn finish(mut self) -> Result<Vec<u8>, String> {
        let directory_offset = self.bytes.len() as u32;
        let directory_size = self.directory.len() as u32;
        let entries = self.paths.len() as u16;
        self.bytes
            .try_reserve(self.directory.len() + END_RECORD_SIZE)
            .map_err(|_| MEMORY_ERROR)?;
        self.bytes.extend_from_slice(&self.directory);
        put32(&mut self.bytes, 0x06054b50);
        put16(&mut self.bytes, 0); // This disk
        put16(&mut self.bytes, 0); // Disk containing the directory
        put16(&mut self.bytes, entries);
        put16(&mut self.bytes, entries);
        put32(&mut self.bytes, directory_size);
        put32(&mut self.bytes, directory_offset);
        put16(&mut self.bytes, 0); // Archive comment length
        Ok(self.bytes)
    }
}

fn valid_component(component: &str) -> bool {
    if component.is_empty()
        || component.ends_with(['.', ' '])
        || component
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return false;
    }

    let stem = component
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    let stem = stem.to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|n| {
            matches!(
                n,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

fn write_entry(bytes: &mut Vec<u8>, crc: u32, size: u32, packed: u32, method: u16, name_len: u16) {
    put16(bytes, 20); // Version needed to extract
    put16(bytes, UTF8);
    put16(bytes, method);
    put16(bytes, 0); // Midnight
    put16(bytes, DOS_DATE);
    put32(bytes, crc);
    put32(bytes, packed);
    put32(bytes, size);
    put16(bytes, name_len);
    put16(bytes, 0); // Extra-field length
}

fn put16(bytes: &mut Vec<u8>, value: u16) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn put32(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_records_include_utf8_crc_and_fixed_date() {
        fn build() -> Vec<u8> {
            let mut archive = Archive::new();
            archive.add("Images/01_Стол.osd", b"123456789").unwrap();
            archive.add("Machine.xml", b"").unwrap();
            archive.finish().unwrap()
        }

        let bytes = build();
        let name = "Images/01_Стол.osd".as_bytes();
        let second = LOCAL_HEADER_SIZE + name.len() + 9;
        let central = second + LOCAL_HEADER_SIZE + "Machine.xml".len();
        let end = bytes.len() - END_RECORD_SIZE;
        assert_eq!(bytes, build());
        assert_eq!(&bytes[..4], b"PK\x03\x04");
        assert_eq!(&bytes[6..14], &[0, 8, 0, 0, 0, 0, 0x21, 0]);
        assert_eq!(&bytes[14..18], &0xcbf43926_u32.to_le_bytes());
        assert_eq!(&bytes[LOCAL_HEADER_SIZE..second - 9], name);
        assert_eq!(&bytes[second - 9..second], b"123456789");
        assert_eq!(&bytes[central..central + 4], b"PK\x01\x02");
        assert_eq!(&bytes[central + 42..central + 46], &[0; 4]);
        let second_central = central + CENTRAL_HEADER_SIZE + name.len();
        assert_eq!(
            &bytes[second_central + 42..second_central + 46],
            &(second as u32).to_le_bytes()
        );
        assert_eq!(&bytes[end..end + 4], b"PK\x05\x06");
        assert_eq!(&bytes[end + 8..end + 12], &[2, 0, 2, 0]);
        assert_eq!(&bytes[end + 16..end + 20], &(central as u32).to_le_bytes());
    }

    #[test]
    fn archive_rejects_unsafe_and_conflicting_paths() {
        let mut archive = Archive::new();
        for path in [
            "",
            "/abs",
            "C:/file",
            "./file",
            "a/../file",
            "a\\file",
            "a//file",
            "a/",
            "NUL.txt",
            "a/file. ",
            "a/\0",
        ] {
            assert!(archive.add(path, b"").is_err(), "{path:?}");
        }
        assert!(
            archive
                .add(&"a".repeat(usize::from(u16::MAX) + 1), b"")
                .is_err()
        );
        archive.add("Images/Стол.osd", b"").unwrap();
        archive.add("Images/Base.osd", b"").unwrap();
        for path in ["images/стол.OSD", "Images", "Images/Base.osd/extra"] {
            assert!(archive.add(path, b"").is_err(), "{path:?}");
        }
    }

    #[test]
    fn archive_accepts_at_most_ten_thousand_entries() {
        let mut archive = Archive::new();
        for i in 0..MAX_FILES {
            archive.add(&format!("{i}.osd"), b"").unwrap();
        }
        assert!(archive.add("extra.osd", b"").is_err());
        let zip = archive.finish().unwrap();
        let end = zip.len() - END_RECORD_SIZE;
        assert_eq!(&zip[end + 10..end + 12], &10_000_u16.to_le_bytes());
    }
}
