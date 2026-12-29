pub mod atomic;
pub mod handler;
pub mod model;
pub mod scanner;

pub use handler::{HandlerRegistry, MetadataHandler};
pub use model::{
    CleanMode, CleanOptions, CleanReport, CoreError, FileReport, FormatKind, MetadataEntry,
    RiskLevel,
};
pub use scanner::{resolve_output_path, scan_path, ScanOptions};
