use crate::core::handler::HandlerRegistry;
use crate::core::model::{CleanMode, CleanOptions, CleanReport, CoreError, FileReport, RiskLevel};
use rayon::prelude::*;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone, Default)]
pub struct ScanOptions {
    pub include_hidden: bool,
    pub max_depth: Option<usize>,
}

pub fn read_header(path: &Path) -> Result<Vec<u8>, CoreError> {
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; 8192];
    let n = file.read(&mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

pub fn inspect_file(path: &Path, registry: &HandlerRegistry) -> Option<FileReport> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }

    let header = read_header(path).ok()?;
    let (handler, format) = registry.find_handler(path, &header)?;

    match handler.inspect(path, format) {
        Ok((entries, warnings)) => {
            let risk = FileReport::compute_risk(&entries);
            Some(FileReport {
                path: path.to_path_buf(),
                format,
                size_bytes: meta.len(),
                entries,
                warnings,
                risk,
                error: None,
            })
        }
        Err(err) => Some(FileReport {
            path: path.to_path_buf(),
            format,
            size_bytes: meta.len(),
            entries: Vec::new(),
            warnings: Vec::new(),
            risk: RiskLevel::Clean,
            error: Some(err.to_string()),
        }),
    }
}

pub fn scan_path(root: &Path, registry: &HandlerRegistry, opts: &ScanOptions) -> Vec<FileReport> {
    if root.is_file() {
        return inspect_file(root, registry).into_iter().collect();
    }

    let mut walker = WalkDir::new(root);
    if let Some(depth) = opts.max_depth {
        walker = walker.max_depth(depth);
    }

    let paths: Vec<PathBuf> = walker
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            if name == "metastrip_clean" || name == ".git" || name == "target" {
                return false;
            }
            if !opts.include_hidden && name.starts_with('.') {
                return false;
            }
            true
        })
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .collect();

    let mut reports: Vec<FileReport> = paths
        .par_iter()
        .filter_map(|p| inspect_file(p, registry))
        .collect();

    // Sort by highest risk first, then alphabetically by path
    reports.sort_by(|a, b| b.risk.cmp(&a.risk).then_with(|| a.path.cmp(&b.path)));
    reports
}

/// Resolves the output path for cleaning a single file based on `root` and `CleanOptions`.
pub fn resolve_output_path(input: &Path, root: &Path, opts: &CleanOptions) -> PathBuf {
    if opts.mode == CleanMode::InPlace {
        return input.to_path_buf();
    }

    let base_out = opts.output_dir.clone().unwrap_or_else(|| {
        if root.is_dir() {
            root.join("metastrip_clean")
        } else {
            input
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .join("metastrip_clean")
        }
    });

    if root.is_dir() {
        if let Ok(rel) = input.strip_prefix(root) {
            return base_out.join(rel);
        }
    }

    let fname = input
        .file_name()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("cleaned_file"));
    base_out.join(fname)
}

pub fn clean_file(
    input: &Path,
    root: &Path,
    registry: &HandlerRegistry,
    opts: &CleanOptions,
) -> Result<CleanReport, CoreError> {
    let header = read_header(input)?;
    let (handler, format) = registry
        .find_handler(input, &header)
        .ok_or_else(|| CoreError::UnsupportedFormat(input.display().to_string()))?;

    let output = resolve_output_path(input, root, opts);
    handler.clean(input, &output, format, opts)
}
