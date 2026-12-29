use crate::core::atomic::write_atomic;
use crate::core::handler::MetadataHandler;
use crate::core::model::{
    classify_risk, CleanOptions, CleanReport, CoreError, FormatKind, MetadataEntry, RiskLevel,
};
use quick_xml::events::Event;
use quick_xml::Reader;
use std::fs::File;
use std::io::{self, Cursor, Read, Write};
use std::path::Path;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const ZIP_MAGIC_LOCAL: &[u8] = b"PK\x03\x04";
const ZIP_MAGIC_EMPTY: &[u8] = b"PK\x05\x06";

const CLEAN_OFFICE_CORE_XML: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/"></cp:coreProperties>"#;
const CLEAN_OFFICE_APP_XML: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"></Properties>"#;
const CLEAN_ODF_META_XML: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?><office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" office:version="1.2"><office:meta/></office:document-meta>"#;

pub struct OfficeHandler;

impl MetadataHandler for OfficeHandler {
    fn detect(&self, path: &Path, header: &[u8]) -> Option<FormatKind> {
        if !(header.starts_with(ZIP_MAGIC_LOCAL) || header.starts_with(ZIP_MAGIC_EMPTY)) {
            return None;
        }

        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            match ext.to_ascii_lowercase().as_str() {
                "docx" | "xlsx" | "pptx" => return Some(FormatKind::Office),
                "odt" | "ods" | "odp" => return Some(FormatKind::OpenDocument),
                _ => {}
            }
        }

        detect_from_archive(path)
    }

    fn inspect(
        &self,
        path: &Path,
        format: FormatKind,
    ) -> Result<(Vec<MetadataEntry>, Vec<String>), CoreError> {
        let file = File::open(path)?;
        let mut archive = ZipArchive::new(file).map_err(|e| CoreError::ParseError(e.to_string()))?;

        let mut entries = Vec::new();
        let mut warnings = Vec::new();

        match format {
            FormatKind::Office => {
                let targets = [
                    ("docProps/core.xml", "core"),
                    ("docProps/app.xml", "app"),
                    ("docProps/custom.xml", "custom"),
                ];
                for (xml_path, short_name) in targets {
                    if let Some(xml) = read_zip_text(&mut archive, xml_path, &mut warnings) {
                        parse_xml_leaf_entries(
                            &xml,
                            xml_path,
                            short_name,
                            "Office Metadata",
                            &mut entries,
                            &mut warnings,
                        );
                    }
                }

                let has_thumbnail = archive
                    .file_names()
                    .any(|n| n.to_ascii_lowercase().starts_with("docprops/thumbnail."));
                if has_thumbnail {
                    entries.push(MetadataEntry::new(
                        "docProps:thumbnail",
                        "Embedded document thumbnail",
                        "Thumbnail",
                        RiskLevel::High,
                        true,
                    ));
                }
            }
            FormatKind::OpenDocument => {
                if let Some(xml) = read_zip_text(&mut archive, "meta.xml", &mut warnings) {
                    parse_xml_leaf_entries(
                        &xml,
                        "meta.xml",
                        "meta",
                        "ODF Metadata",
                        &mut entries,
                        &mut warnings,
                    );
                }

                let has_thumbnail = archive
                    .file_names()
                    .any(|n| n.eq_ignore_ascii_case("Thumbnails/thumbnail.png"));
                if has_thumbnail {
                    entries.push(MetadataEntry::new(
                        "Thumbnails:thumbnail",
                        "Embedded document thumbnail",
                        "Thumbnail",
                        RiskLevel::High,
                        true,
                    ));
                }
            }
            other => return Err(CoreError::UnsupportedFormat(other.to_string())),
        }

        Ok((entries, warnings))
    }

    fn clean(
        &self,
        input: &Path,
        output: &Path,
        format: FormatKind,
        opts: &CleanOptions,
    ) -> Result<CleanReport, CoreError> {
        let (before_entries, mut warnings) = self.inspect(input, format)?;

        if opts.dry_run {
            let removed_count = before_entries.iter().filter(|e| e.will_remove).count();
            let remaining_entries = before_entries
                .into_iter()
                .filter(|e| !e.will_remove)
                .collect();
            return Ok(CleanReport {
                input_path: input.to_path_buf(),
                output_path: output.to_path_buf(),
                format,
                removed_count,
                remaining_entries,
                warnings,
                dry_run: true,
            });
        }

        if !matches!(format, FormatKind::Office | FormatKind::OpenDocument) {
            return Err(CoreError::UnsupportedFormat(format.to_string()));
        }

        let in_file = File::open(input)?;
        let mut archive =
            ZipArchive::new(in_file).map_err(|e| CoreError::CleanError(e.to_string()))?;

        let mut out_buf = Vec::new();
        {
            let mut writer = ZipWriter::new(Cursor::new(&mut out_buf));

            for i in 0..archive.len() {
                let mut entry = archive
                    .by_index(i)
                    .map_err(|e| CoreError::CleanError(e.to_string()))?;
                let name = entry.name().to_string();
                let name_lower = name.to_ascii_lowercase();

                if entry.is_dir() {
                    let options =
                        SimpleFileOptions::default().compression_method(entry.compression());
                    writer
                        .add_directory(&name, options)
                        .map_err(|e| CoreError::CleanError(e.to_string()))?;
                    continue;
                }

                match format {
                    FormatKind::Office => {
                        if name_lower == "docprops/custom.xml"
                            || name_lower.starts_with("docprops/thumbnail.")
                        {
                            continue;
                        }

                        let options =
                            SimpleFileOptions::default().compression_method(entry.compression());
                        writer
                            .start_file(&name, options)
                            .map_err(|e| CoreError::CleanError(e.to_string()))?;

                        if name_lower == "docprops/core.xml" {
                            writer.write_all(CLEAN_OFFICE_CORE_XML)?;
                        } else if name_lower == "docprops/app.xml" {
                            writer.write_all(CLEAN_OFFICE_APP_XML)?;
                        } else {
                            io::copy(&mut entry, &mut writer)?;
                        }
                    }
                    FormatKind::OpenDocument => {
                        if name_lower == "thumbnails/thumbnail.png" {
                            continue;
                        }

                        let compression = if name == "mimetype" {
                            CompressionMethod::Stored
                        } else {
                            entry.compression()
                        };
                        let options = SimpleFileOptions::default().compression_method(compression);
                        writer
                            .start_file(&name, options)
                            .map_err(|e| CoreError::CleanError(e.to_string()))?;

                        if name_lower == "meta.xml" {
                            writer.write_all(CLEAN_ODF_META_XML)?;
                        } else {
                            io::copy(&mut entry, &mut writer)?;
                        }
                    }
                    other => return Err(CoreError::UnsupportedFormat(other.to_string())),
                }
            }

            writer
                .finish()
                .map_err(|e| CoreError::CleanError(e.to_string()))?;
        }

        write_atomic(output, &out_buf, Some(input))?;

        let (remaining_entries, mut post_warnings) = self.inspect(output, format)?;
        warnings.append(&mut post_warnings);
        let removed_count = before_entries
            .len()
            .saturating_sub(remaining_entries.len());

        Ok(CleanReport {
            input_path: input.to_path_buf(),
            output_path: output.to_path_buf(),
            format,
            removed_count,
            remaining_entries,
            warnings,
            dry_run: false,
        })
    }
}

fn detect_from_archive(path: &Path) -> Option<FormatKind> {
    let file = File::open(path).ok()?;
    let archive = ZipArchive::new(file).ok()?;

    let mut has_office_marker = false;
    let mut has_meta_xml = false;
    let mut has_mimetype = false;

    for name in archive.file_names() {
        if name.eq_ignore_ascii_case("docProps/core.xml") || name == "[Content_Types].xml" {
            has_office_marker = true;
            break;
        }
        if name == "meta.xml" {
            has_meta_xml = true;
        } else if name == "mimetype" {
            has_mimetype = true;
        }
    }

    if has_office_marker {
        Some(FormatKind::Office)
    } else if has_meta_xml && has_mimetype {
        Some(FormatKind::OpenDocument)
    } else {
        None
    }
}

fn read_zip_text(
    archive: &mut ZipArchive<File>,
    entry_name: &str,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let mut file = match archive.by_name(entry_name) {
        Ok(f) => f,
        Err(zip::result::ZipError::FileNotFound) => return None,
        Err(e) => {
            warnings.push(format!("Failed to read {}: {}", entry_name, e));
            return None;
        }
    };

    let mut buf = String::new();
    if let Err(e) = file.read_to_string(&mut buf) {
        warnings.push(format!("Failed to decode {} as UTF-8: {}", entry_name, e));
        return None;
    }

    Some(buf)
}

fn parse_xml_leaf_entries(
    xml: &str,
    xml_path: &str,
    short_name: &str,
    category: &str,
    entries: &mut Vec<MetadataEntry>,
    warnings: &mut Vec<String>,
) {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    // Stack items: (local_tag_name, has_child_element, accumulated_text)
    let mut stack: Vec<(String, bool, String)> = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                if let Some(parent) = stack.last_mut() {
                    parent.1 = true;
                }
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                stack.push((local, false, String::new()));
            }
            Ok(Event::Empty(_)) => {
                if let Some(parent) = stack.last_mut() {
                    parent.1 = true;
                }
            }
            Ok(Event::Text(e)) => {
                if let Some(top) = stack.last_mut() {
                    if !top.1 {
                        let decoded = e
                            .unescape()
                            .map(|s| s.into_owned())
                            .unwrap_or_else(|_| String::from_utf8_lossy(e.as_ref()).into_owned());
                        top.2.push_str(&decoded);
                    }
                }
            }
            Ok(Event::CData(e)) => {
                if let Some(top) = stack.last_mut() {
                    if !top.1 {
                        top.2
                            .push_str(String::from_utf8_lossy(e.as_ref()).as_ref());
                    }
                }
            }
            Ok(Event::End(_)) => {
                if let Some((tag, has_child, text)) = stack.pop() {
                    if !has_child {
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            entries.push(MetadataEntry::new(
                                format!("{}:{}", short_name, tag),
                                trimmed,
                                category,
                                classify_risk(&tag),
                                true,
                            ));
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                warnings.push(format!("XML parse warning in {}: {}", xml_path, e));
                break;
            }
            _ => {}
        }
    }
}
