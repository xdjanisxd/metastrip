use crate::core::model::CoreError;
use std::fs;
use std::io::Write;
use std::path::Path;
use tempfile::NamedTempFile;

/// Writes `data` atomically to `target_path` by writing to a temporary file
/// in the same directory, flushing, syncing, and atomically persisting it.
/// Preserves permissions from `source_path` when available.
pub fn write_atomic(
    target_path: &Path,
    data: &[u8],
    source_path: Option<&Path>,
) -> Result<(), CoreError> {
    if let Some(parent) = target_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let parent_dir = target_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let mut tmp = NamedTempFile::new_in(parent_dir)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;

    if let Some(src) = source_path {
        if let Ok(meta) = fs::metadata(src) {
            let _ = fs::set_permissions(tmp.path(), meta.permissions());
        }
    }

    tmp.persist(target_path)
        .map_err(|e| CoreError::Io(e.error))?;

    Ok(())
}
