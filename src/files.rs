//! Safe handling of the small JSON files that hold everything the user configured.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Writes a sibling temporary file before replacing the destination, so that a crash while saving
/// never leaves an incomplete file behind. Creates the parent folder if necessary.
pub fn write_atomically(path: &Path, contents: &[u8]) -> io::Result<()> {
    let (parent, file_name) = parent_and_name(path)?;
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".{file_name}.{}.tmp", timestamp().as_nanos()));

    let result = File::create(&temporary)
        .and_then(|mut file| {
            file.write_all(contents)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Renames an unreadable file to `<name>.corrupt-<timestamp>.<extension>` so that nothing in it is
/// lost, and returns the new path.
pub fn set_aside_corrupt(path: &Path) -> io::Result<PathBuf> {
    let (parent, file_name) = parent_and_name(path)?;
    let (stem, extension) = file_name.rsplit_once('.').unwrap_or((file_name, "bak"));
    let corrupt = parent.join(format!(
        "{stem}.corrupt-{}.{extension}",
        timestamp().as_millis()
    ));
    fs::rename(path, &corrupt)?;
    Ok(corrupt)
}

fn parent_and_name(path: &Path) -> io::Result<(&Path, &str)> {
    path.parent()
        .zip(path.file_name().and_then(|name| name.to_str()))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "path has no parent folder or no usable file name",
            )
        })
}

fn timestamp() -> std::time::Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}
