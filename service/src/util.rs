use async_zip::tokio::read::seek::ZipFileReader;
use regex::Regex;
use std::ffi::OsStr;
use std::process::Command;
use std::{io::Read, io::SeekFrom, path::Path, path::PathBuf};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, BufReader};

use crate::service_error::ServiceError;

pub fn prettify_file_name(file: &PathBuf, is_dir: bool) -> String {
    let extension = file.extension();
    let mut file_name: String = String::from(
        file.file_name()
            .unwrap_or(OsStr::new("unknown_filename"))
            .to_str()
            .unwrap(),
    );

    if !is_dir {
        match extension {
            Some(ext) => {
                file_name = String::from(&file_name[0..file_name.len() - ext.len() - 1]);
            }
            None => {}
        }
    }

    let remove_whitespace = Regex::new(r" {2,}").unwrap();

    file_name = file_name
        .replace("_", " ")
        .replace("-", " ")
        .replace("+", " ");

    file_name = String::from(remove_whitespace.replace_all(&file_name, " "));

    file_name = String::from(file_name.trim());

    file_name
}

pub fn cleanse_evil_from_name(name: &str) -> String {
    String::from(
        name.replace("\\", " ")
            .replace("/", " ")
            .replace(":", " ")
            .replace("*", " ")
            .replace("?", " ")
            .replace("\"", " ")
            .replace("<", " ")
            .replace(">", " ")
            .replace("|", " ")
            .trim(),
    )
}

pub fn open_folder_in_explorer(path: &PathBuf) {
    let path = path.to_str().unwrap();
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("explorer").arg(path).output().unwrap();
    }

    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(path).output().unwrap();
    }

    #[cfg(target_os = "linux")]
    {
        let _ = Command::new("xdg-open").arg(path).output().unwrap();
    }
}

pub fn get_folder_size(path: &PathBuf) -> u64 {
    std::fs::read_dir(path)
        .unwrap()
        .map(|f| f.unwrap().metadata().unwrap().len())
        .sum()
}

pub fn read_file_as_text(path: &PathBuf) -> Result<String, ServiceError> {
    let mut file = std::fs::File::open(path)?;
    let mut contents = String::new();
    file.read_to_string(&mut contents)?;
    Ok(contents)
}

/// Opens a zip or 3mf file that may come from anyone. Always use this instead of opening the zip reader directly.
///
/// The zip reader reserves memory for as many files as the zip says it has, before looking for them. A tiny file could
/// say it has billions, and failing to get that much memory ends the whole program.
pub async fn open_zip(path: impl AsRef<Path>) -> Result<ZipFileReader<BufReader<File>>, ServiceError> {
    let mut file = File::open(path).await?;

    if !can_hold_its_entries(&mut file).await? {
        return Err(ServiceError::InternalError(String::from("Zip file is damaged")));
    }

    file.seek(SeekFrom::Start(0)).await?;

    Ok(ZipFileReader::with_tokio(BufReader::new(file)).await?)
}

async fn can_hold_its_entries(file: &mut File) -> Result<bool, ServiceError> {
    const END: &[u8] = b"PK\x05\x06";
    const ZIP64_LOCATOR: &[u8] = b"PK\x06\x07";
    const ZIP64_LOCATOR_LENGTH: usize = 20;
    // The end record can be followed by a comment of up to 64 KiB
    const MAX_TAIL: u64 = 70 * 1024;
    // Of what a zip stores for each file, without the name
    const MIN_ENTRY_LENGTH: u64 = 46;
    const MAX_ENTRIES: u64 = 1_000_000;

    let length = file.seek(SeekFrom::End(0)).await?;
    file.seek(SeekFrom::Start(length.saturating_sub(MAX_TAIL))).await?;

    let mut tail = Vec::new();
    file.read_to_end(&mut tail).await?;

    // Without an end record, the zip reader gives an error by itself
    let Some(end) = tail.windows(END.len()).rposition(|bytes| bytes == END) else {
        return Ok(true);
    };

    // The normal end record can't hold a number above 65535, so only the zip64 one matters
    let Some(locator) = end.checked_sub(ZIP64_LOCATOR_LENGTH).map(|start| &tail[start..end]) else {
        return Ok(true);
    };

    if !locator.starts_with(ZIP64_LOCATOR) {
        return Ok(true);
    }

    let record_offset = u64::from_le_bytes(locator[8..16].try_into().unwrap());

    if record_offset > length {
        return Ok(false);
    }

    let mut record = [0; 40];
    file.seek(SeekFrom::Start(record_offset)).await?;

    if file.read_exact(&mut record).await.is_err() {
        return Ok(false);
    }

    let entry_count = u64::from_le_bytes(record[32..40].try_into().unwrap());

    Ok(entry_count <= MAX_ENTRIES.min(length / MIN_ENTRY_LENGTH))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zip64(entry_count: u64) -> Vec<u8> {
        let mut bytes = b"PK\x06\x06".to_vec();
        bytes.extend([0; 20]);
        bytes.extend(entry_count.to_le_bytes());
        bytes.extend(entry_count.to_le_bytes());
        bytes.extend([0; 16]);
        bytes.extend(b"PK\x06\x07\0\0\0\0");
        bytes.extend([0; 8]);
        bytes.extend([1, 0, 0, 0]);
        bytes.extend(b"PK\x05\x06\0\0\0\0");
        bytes.extend([255; 12]);
        bytes.extend([0; 2]);
        bytes
    }

    // Reserving memory for this many files would abort the test process
    #[test]
    fn zip_with_an_impossible_number_of_files_is_refused() {
        let path = std::env::temp_dir().join(format!("open_zip_test_{}.zip", std::process::id()));
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();

        for (entry_count, is_ok) in [(0, true), (1 << 40, false), (u64::MAX, false)] {
            std::fs::write(&path, zip64(entry_count)).unwrap();
            let result = runtime.block_on(open_zip(&path));
            assert_eq!(result.is_ok(), is_ok, "{}", entry_count);
        }

        std::fs::remove_file(&path).unwrap();
    }
}
