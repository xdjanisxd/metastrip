use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Unsupported file format: {0}")]
    UnsupportedFormat(String),
    #[error("Failed to parse file metadata: {0}")]
    ParseError(String),
    #[error("Failed to clean file metadata: {0}")]
    CleanError(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum RiskLevel {
    Clean,
    Low,
    Medium,
    High,
}

impl fmt::Display for RiskLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RiskLevel::Clean => write!(f, "CLEAN"),
            RiskLevel::Low => write!(f, "LOW"),
            RiskLevel::Medium => write!(f, "MEDIUM"),
            RiskLevel::High => write!(f, "HIGH"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum FormatKind {
    Jpeg,
    Png,
    WebP,
    Pdf,
    Office,
    OpenDocument,
    Mp3,
    Flac,
    Ogg,
    Wav,
    M4a,
    Mp4,
    Mov,
    M4v,
    Svg,
    Heic,
    Avif,
}

impl fmt::Display for FormatKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FormatKind::Jpeg => write!(f, "JPEG"),
            FormatKind::Png => write!(f, "PNG"),
            FormatKind::WebP => write!(f, "WEBP"),
            FormatKind::Pdf => write!(f, "PDF"),
            FormatKind::Office => write!(f, "OFFICE"),
            FormatKind::OpenDocument => write!(f, "ODF"),
            FormatKind::Mp3 => write!(f, "MP3"),
            FormatKind::Flac => write!(f, "FLAC"),
            FormatKind::Ogg => write!(f, "OGG"),
            FormatKind::Wav => write!(f, "WAV"),
            FormatKind::M4a => write!(f, "M4A"),
            FormatKind::Mp4 => write!(f, "MP4"),
            FormatKind::Mov => write!(f, "MOV"),
            FormatKind::M4v => write!(f, "M4V"),
            FormatKind::Svg => write!(f, "SVG"),
            FormatKind::Heic => write!(f, "HEIC"),
            FormatKind::Avif => write!(f, "AVIF"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetadataEntry {
    pub key: String,
    pub value: String,
    pub category: String,
    pub risk: RiskLevel,
    pub will_remove: bool,
}

impl MetadataEntry {
    pub fn new(
        key: impl Into<String>,
        value: impl Into<String>,
        category: impl Into<String>,
        risk: RiskLevel,
        will_remove: bool,
    ) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            category: category.into(),
            risk,
            will_remove,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileReport {
    pub path: PathBuf,
    pub format: FormatKind,
    pub size_bytes: u64,
    pub entries: Vec<MetadataEntry>,
    pub warnings: Vec<String>,
    pub risk: RiskLevel,
    pub error: Option<String>,
}

impl FileReport {
    pub fn compute_risk(entries: &[MetadataEntry]) -> RiskLevel {
        entries
            .iter()
            .map(|e| e.risk)
            .max()
            .unwrap_or(RiskLevel::Clean)
    }

    pub fn removable_count(&self) -> usize {
        self.entries.iter().filter(|e| e.will_remove).count()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CleanMode {
    SafeCopy,
    InPlace,
}

#[derive(Debug, Clone)]
pub struct CleanOptions {
    pub mode: CleanMode,
    pub output_dir: Option<PathBuf>,
    pub keep_orientation: bool,
    pub dry_run: bool,
    pub keep_keys: HashSet<String>,
}

impl Default for CleanOptions {
    fn default() -> Self {
        Self {
            mode: CleanMode::SafeCopy,
            output_dir: None,
            keep_orientation: true,
            dry_run: false,
            keep_keys: HashSet::new(),
        }
    }
}

impl CleanOptions {
    /// Returns true if the given metadata key should be preserved during cleaning.
    pub fn should_keep(&self, key: &str) -> bool {
        self.keep_keys.contains(key)
    }

    /// Returns true if an inspected metadata entry will be removed under these options.
    pub fn will_remove_entry(&self, entry: &MetadataEntry) -> bool {
        if self.should_keep(&entry.key) {
            return false;
        }
        if entry.key == "EXIF:Orientation" {
            return !self.keep_orientation;
        }
        entry.will_remove
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanReport {
    pub input_path: PathBuf,
    pub output_path: PathBuf,
    pub format: FormatKind,
    pub removed_count: usize,
    pub remaining_entries: Vec<MetadataEntry>,
    pub warnings: Vec<String>,
    pub dry_run: bool,
}

/// Helper to classify a metadata key into a privacy RiskLevel.
pub fn classify_risk(key: &str) -> RiskLevel {
    let lower = key.to_ascii_lowercase();

    // High risk: location, identity, unique device identifiers, local paths, embedded thumbnails
    let high_patterns = [
        "gps",
        "latitude",
        "longitude",
        "altitude",
        "serial",
        "author",
        "creator",
        "lastmodifiedby",
        "last_modified_by",
        "owner",
        "artist",
        "email",
        "mail",
        "user",
        "thumbnail",
        "comment",
        "description",
        "path",
        "manager",
        "subject",
        "title",
        "keywords",
        "location",
        "xyz",
        "picture",
        "artwork",
        "cover",
    ];
    if high_patterns.iter().any(|p| lower.contains(p)) {
        return RiskLevel::High;
    }

    // Medium risk: device/software fingerprinting, timestamps, organization
    let medium_patterns = [
        "make",
        "model",
        "lens",
        "software",
        "producer",
        "application",
        "company",
        "date",
        "time",
        "created",
        "modified",
        "revision",
        "editing",
        "xmp",
        "iptc",
        "exif",
        "text",
        "ztxt",
        "itxt",
        "history",
        "copyright",
        "template",
        "encoder",
        "device",
        "creation",
        "inkscape",
        "sodipodi",
        "rdf",
        "udta",
    ];
    if medium_patterns.iter().any(|p| lower.contains(p)) {
        return RiskLevel::Medium;
    }

    RiskLevel::Low
}
