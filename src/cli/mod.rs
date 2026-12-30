use crate::core::handler::HandlerRegistry;
use crate::core::model::{CleanMode, CleanOptions, CleanReport, CoreError, FileReport, RiskLevel};
use crate::core::scanner::{clean_file, inspect_file, scan_path, ScanOptions};
use clap::{Parser, Subcommand};
use rayon::prelude::*;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser, Debug)]
#[command(
    name = "metastrip",
    version,
    about = "Lightweight privacy-focused bulk metadata inspector and cleaner (TUI + CLI)"
)]
pub struct Cli {
    /// Directory or file to open in TUI mode (defaults to current directory)
    #[arg(value_name = "PATH")]
    pub path: Option<PathBuf>,

    /// Include hidden files and directories when scanning
    #[arg(long, global = true)]
    pub include_hidden: bool,

    /// Maximum directory traversal depth
    #[arg(long, global = true)]
    pub max_depth: Option<usize>,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Scan a file or directory and report detected metadata and privacy risk
    Scan {
        /// Directory or file to scan
        #[arg(default_value = ".")]
        path: PathBuf,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },

    /// Inspect all metadata entries in a single file
    Inspect {
        /// File to inspect
        path: PathBuf,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },

    /// Strip privacy-sensitive metadata from supported files
    Clean {
        /// Directory or file to clean
        #[arg(default_value = ".")]
        path: PathBuf,

        /// Modify files in place instead of writing safe copies
        #[arg(long)]
        in_place: bool,

        /// Output directory for cleaned copies (ignored with --in-place)
        #[arg(short, long)]
        out_dir: Option<PathBuf>,

        /// Preview changes without writing any files
        #[arg(long)]
        dry_run: bool,

        /// Also remove image EXIF orientation tag
        #[arg(long)]
        strip_orientation: bool,

        /// Metadata key to preserve (repeatable, e.g. --keep EXIF:Make --keep PDF:Author)
        #[arg(long = "keep", value_name = "KEY")]
        keep: Vec<String>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },

    /// Verify that no files exceed the allowed metadata risk threshold
    Verify {
        /// Directory or file to verify
        #[arg(default_value = ".")]
        path: PathBuf,

        /// Fail on LOW risk metadata as well (default fails on MEDIUM and HIGH)
        #[arg(long)]
        strict: bool,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Serialize)]
struct PathError {
    path: PathBuf,
    error: String,
}

#[derive(Debug, Serialize)]
struct CleanOutput {
    dry_run: bool,
    cleaned: Vec<CleanReport>,
    errors: Vec<PathError>,
    total_removed: usize,
}

#[derive(Debug, Serialize)]
struct VerifyOutput {
    clean: bool,
    strict: bool,
    threshold: RiskLevel,
    checked_files: usize,
    leaking_files: Vec<FileReport>,
    errors: Vec<PathError>,
}

pub fn execute(cli: Cli) -> ExitCode {
    match run(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode, CoreError> {
    let scan_opts = ScanOptions {
        include_hidden: cli.include_hidden,
        max_depth: cli.max_depth,
    };

    match cli.command {
        None => {
            let target = cli.path.unwrap_or_else(|| PathBuf::from("."));
            crate::tui::run(target, scan_opts)
                .map_err(|e| CoreError::Io(std::io::Error::other(e.to_string())))?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Commands::Scan { path, json }) => cmd_scan(&path, &scan_opts, json),
        Some(Commands::Inspect { path, json }) => cmd_inspect(&path, json),
        Some(Commands::Clean {
            path,
            in_place,
            out_dir,
            dry_run,
            strip_orientation,
            keep,
            json,
        }) => {
            let clean_opts = CleanOptions {
                mode: if in_place {
                    CleanMode::InPlace
                } else {
                    CleanMode::SafeCopy
                },
                output_dir: out_dir,
                keep_orientation: !strip_orientation,
                keep_keys: keep.into_iter().collect(),
                dry_run,
            };
            cmd_clean(&path, &scan_opts, &clean_opts, json)
        }
        Some(Commands::Verify { path, strict, json }) => {
            cmd_verify(&path, &scan_opts, strict, json)
        }
    }
}

fn ensure_exists(path: &Path) -> Result<(), CoreError> {
    if !path.exists() {
        return Err(CoreError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("path not found: {}", path.display()),
        )));
    }
    Ok(())
}

fn print_json<T: Serialize>(value: &T) -> Result<(), CoreError> {
    let encoded =
        serde_json::to_string_pretty(value).map_err(|e| CoreError::ParseError(e.to_string()))?;
    println!("{encoded}");
    Ok(())
}

fn cmd_scan(path: &Path, scan_opts: &ScanOptions, json: bool) -> Result<ExitCode, CoreError> {
    ensure_exists(path)?;
    let registry = HandlerRegistry::with_default_handlers();
    let reports = scan_path(path, &registry, scan_opts);

    if json {
        print_json(&reports)?;
        return Ok(ExitCode::SUCCESS);
    }

    if reports.is_empty() {
        println!("No supported files found in {}", path.display());
        return Ok(ExitCode::SUCCESS);
    }

    println!("{:<8} {:<8} {:>9}  PATH", "RISK", "FORMAT", "REMOVABLE");
    println!("{:-<8} {:-<8} {:-<9}  {:-<40}", "", "", "", "");

    let mut high = 0usize;
    let mut medium = 0usize;
    let mut low = 0usize;
    let mut clean = 0usize;
    let mut errors = 0usize;
    let mut total_removable = 0usize;

    for report in &reports {
        if let Some(ref err) = report.error {
            errors += 1;
            println!(
                "{:<8} {:<8} {:>9}  {} (error: {})",
                "ERROR",
                report.format,
                "-",
                report.path.display(),
                err
            );
            continue;
        }

        match report.risk {
            RiskLevel::High => high += 1,
            RiskLevel::Medium => medium += 1,
            RiskLevel::Low => low += 1,
            RiskLevel::Clean => clean += 1,
        }

        let removable = report.removable_count();
        total_removable += removable;
        println!(
            "{:<8} {:<8} {:>9}  {}",
            report.risk,
            report.format,
            removable,
            report.path.display()
        );
    }

    println!(
        "\nSummary: {} file(s) scanned | {} HIGH, {} MEDIUM, {} LOW, {} CLEAN, {} ERROR | {} removable field(s)",
        reports.len(),
        high,
        medium,
        low,
        clean,
        errors,
        total_removable
    );

    Ok(ExitCode::SUCCESS)
}

fn cmd_inspect(path: &Path, json: bool) -> Result<ExitCode, CoreError> {
    ensure_exists(path)?;
    if !path.is_file() {
        return Err(CoreError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("not a file: {}", path.display()),
        )));
    }

    let registry = HandlerRegistry::with_default_handlers();
    let report = inspect_file(path, &registry)
        .ok_or_else(|| CoreError::UnsupportedFormat(path.display().to_string()))?;

    if json {
        print_json(&report)?;
        return Ok(if report.error.is_some() {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        });
    }

    if let Some(ref err) = report.error {
        eprintln!(
            "Failed to inspect {} ({}): {}",
            report.path.display(),
            report.format,
            err
        );
        return Ok(ExitCode::FAILURE);
    }

    println!("File:   {}", report.path.display());
    println!("Format: {}", report.format);
    println!("Size:   {} bytes", report.size_bytes);
    println!("Risk:   {}", report.risk);

    if report.entries.is_empty() {
        println!("\nNo metadata entries found.");
    } else {
        println!(
            "\n{:<8} {:<14} {:<24} {:<8} VALUE",
            "RISK", "CATEGORY", "KEY", "ACTION"
        );
        println!("{:-<8} {:-<14} {:-<24} {:-<8} {:-<24}", "", "", "", "", "");
        for entry in &report.entries {
            let action = if entry.will_remove { "REMOVE" } else { "KEEP" };
            println!(
                "{:<8} {:<14} {:<24} {:<8} {}",
                entry.risk, entry.category, entry.key, action, entry.value
            );
        }
    }

    if !report.warnings.is_empty() {
        println!("\nWarnings:");
        for warning in &report.warnings {
            println!("  - {warning}");
        }
    }

    Ok(ExitCode::SUCCESS)
}

fn cmd_clean(
    path: &Path,
    scan_opts: &ScanOptions,
    clean_opts: &CleanOptions,
    json: bool,
) -> Result<ExitCode, CoreError> {
    ensure_exists(path)?;
    let registry = HandlerRegistry::with_default_handlers();
    let reports = scan_path(path, &registry, scan_opts);
    let dry_run = clean_opts.dry_run;

    let mut errors: Vec<PathError> = reports
        .iter()
        .filter_map(|r| {
            r.error.as_ref().map(|err| PathError {
                path: r.path.clone(),
                error: err.clone(),
            })
        })
        .collect();

    let targets: Vec<PathBuf> = reports
        .into_iter()
        .filter(|r| r.error.is_none() && r.entries.iter().any(|e| clean_opts.will_remove_entry(e)))
        .map(|r| r.path)
        .collect();

    let results: Vec<Result<CleanReport, PathError>> = targets
        .par_iter()
        .map(|file_path| {
            clean_file(file_path, path, &registry, clean_opts).map_err(|err| PathError {
                path: file_path.clone(),
                error: err.to_string(),
            })
        })
        .collect();

    let mut cleaned = Vec::new();
    for res in results {
        match res {
            Ok(report) => cleaned.push(report),
            Err(err) => errors.push(err),
        }
    }

    cleaned.sort_by(|a, b| a.input_path.cmp(&b.input_path));
    errors.sort_by(|a, b| a.path.cmp(&b.path));
    let total_removed: usize = cleaned.iter().map(|r| r.removed_count).sum();

    if json {
        let output = CleanOutput {
            dry_run,
            cleaned,
            errors,
            total_removed,
        };
        let has_errors = !output.errors.is_empty();
        print_json(&output)?;
        return Ok(if has_errors {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        });
    }

    if cleaned.is_empty() && errors.is_empty() {
        println!(
            "No files with removable metadata found in {}",
            path.display()
        );
        return Ok(ExitCode::SUCCESS);
    }

    let prefix = if dry_run { "[DRY RUN] " } else { "" };
    for report in &cleaned {
        println!(
            "{prefix}{} -> {} (removed {} field(s))",
            report.input_path.display(),
            report.output_path.display(),
            report.removed_count
        );
        for warning in &report.warnings {
            println!("  warning: {warning}");
        }
    }

    for err in &errors {
        eprintln!("error: {}: {}", err.path.display(), err.error);
    }

    println!(
        "\nSummary: {}{} file(s) processed | {} field(s) removed | {} error(s)",
        prefix,
        cleaned.len(),
        total_removed,
        errors.len()
    );

    Ok(if errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn cmd_verify(
    path: &Path,
    scan_opts: &ScanOptions,
    strict: bool,
    json: bool,
) -> Result<ExitCode, CoreError> {
    ensure_exists(path)?;
    let registry = HandlerRegistry::with_default_handlers();
    let reports = scan_path(path, &registry, scan_opts);

    let threshold = if strict {
        RiskLevel::Low
    } else {
        RiskLevel::Medium
    };

    let checked_files = reports.len();
    let mut leaking_files = Vec::new();
    let mut errors = Vec::new();

    for report in reports {
        if let Some(err) = report.error {
            errors.push(PathError {
                path: report.path,
                error: err,
            });
        } else if report.risk >= threshold {
            leaking_files.push(report);
        }
    }

    let is_clean = leaking_files.is_empty() && errors.is_empty();

    if json {
        let output = VerifyOutput {
            clean: is_clean,
            strict,
            threshold,
            checked_files,
            leaking_files,
            errors,
        };
        print_json(&output)?;
        return Ok(if is_clean {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }

    if is_clean {
        println!(
            "PASS: {checked_files} file(s) checked, no metadata at or above {threshold} risk."
        );
        return Ok(ExitCode::SUCCESS);
    }

    if !leaking_files.is_empty() {
        println!(
            "FAIL: {} file(s) contain metadata at or above {} risk:",
            leaking_files.len(),
            threshold
        );
        for report in &leaking_files {
            println!(
                "  {:<8} {:<8} {:>4} removable  {}",
                report.risk,
                report.format,
                report.removable_count(),
                report.path.display()
            );
        }
    }

    for err in &errors {
        eprintln!("error: {}: {}", err.path.display(), err.error);
    }

    println!(
        "\nSummary: {checked_files} file(s) checked | {} leaking | {} error(s)",
        leaking_files.len(),
        errors.len()
    );

    Ok(ExitCode::FAILURE)
}
