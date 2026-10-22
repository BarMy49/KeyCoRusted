use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use serde::de::DeserializeOwned;

const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Cannot read {}: {error}", path.display())),
    };
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(format!(
            "{} exceeds the 4 MiB configuration limit",
            path.display()
        ));
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "Invalid {}: {error}. The original file is preserved.",
            path.display()
        )
    })?;
    if !value.is_object() {
        return Err(format!(
            "Invalid {}: configuration must be a JSON object. The original file is preserved.",
            path.display()
        ));
    }
    serde_json::from_value(value).map(Some).map_err(|error| {
        format!(
            "Invalid {}: {error}. The original file is preserved.",
            path.display()
        )
    })
}

pub fn write_json(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let _: Option<serde_json::Value> = read_json(path)?;
    write_atomic(path, bytes)
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let name = path
        .file_name()
        .ok_or("File name is missing")?
        .to_string_lossy();
    let temporary = parent.join(format!(
        ".{name}.{}-{}.tmp",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| error.to_string())?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|error| error.to_string())?;
        drop(file);
        replace(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(|error| format!("Cannot save {}: {error}", path.display()))
}

#[cfg(windows)]
fn replace(temporary: &Path, target: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        },
        core::PCWSTR,
    };
    let source = temporary
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let destination = target
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    unsafe {
        MoveFileExW(
            PCWSTR(source.as_ptr()),
            PCWSTR(destination.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|error| error.to_string())
}

#[cfg(not(windows))]
fn replace(temporary: &Path, target: &Path) -> Result<(), String> {
    fs::rename(temporary, target).map_err(|error| error.to_string())
}

pub struct DataLock {
    _file: File,
}

impl DataLock {
    pub fn acquire(directory: &Path) -> Result<Self, String> {
        fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join(".keycorusted.lock"))
            .map_err(|error| error.to_string())?;
        file.try_lock().map_err(|error| {
            format!(
                "Cannot lock {}. Another app may be using this configuration: {error}",
                directory.display()
            )
        })?;
        Ok(Self { _file: file })
    }
}

#[cfg(test)]
pub fn test_directory(label: &str) -> std::path::PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "keycorusted-{label}-{}-{}",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&directory).unwrap();
    directory
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_json_is_preserved_and_missing_files_are_distinct() {
        let directory = test_directory("storage");
        let path = directory.join("settings.json");
        assert!(read_json::<serde_json::Value>(&path).unwrap().is_none());
        fs::write(&path, b"broken").unwrap();
        assert!(write_json(&path, b"{}").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"broken");
        fs::write(&path, b"[]").unwrap();
        assert!(write_json(&path, b"{}").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"[]");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn atomic_replace_and_exclusive_lock_recover_after_failure() {
        let directory = test_directory("atomic");
        let lock = DataLock::acquire(&directory).unwrap();
        assert!(DataLock::acquire(&directory).is_err());
        drop(lock);
        assert!(DataLock::acquire(&directory).is_ok());
        let path = directory.join("data.json");
        write_json(&path, b"{}").unwrap();
        write_json(&path, b"{\"value\":1}").unwrap();
        assert_eq!(
            read_json::<serde_json::Value>(&path).unwrap().unwrap()["value"],
            1
        );
        let blocked = directory.join("blocked");
        fs::create_dir(&blocked).unwrap();
        assert!(write_atomic(&blocked, b"data").is_err());
        assert!(!fs::read_dir(&directory).unwrap().any(|entry| {
            entry
                .unwrap()
                .path()
                .extension()
                .is_some_and(|value| value == "tmp")
        }));
        fs::remove_dir_all(directory).unwrap();
    }
}
