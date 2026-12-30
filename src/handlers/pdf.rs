use crate::core::atomic::write_atomic;
use crate::core::handler::MetadataHandler;
use crate::core::model::{
    classify_risk, CleanOptions, CleanReport, CoreError, FormatKind, MetadataEntry, RiskLevel,
};
use lopdf::{Document, Object, ObjectId};
use std::fs;
use std::path::Path;

const INCREMENTAL_UPDATE_WARNING: &str =
    "Incremental update detected (multiple %%EOF markers): earlier revisions may still exist in raw PDF bytes.";

pub struct PdfHandler;

impl MetadataHandler for PdfHandler {
    fn detect(&self, _path: &Path, header: &[u8]) -> Option<FormatKind> {
        let is_pdf_magic = header.starts_with(b"%PDF-");
        let is_pdf_infer = infer::get(header)
            .map(|t| t.mime_type() == "application/pdf")
            .unwrap_or(false);

        if is_pdf_magic || is_pdf_infer {
            Some(FormatKind::Pdf)
        } else {
            None
        }
    }

    fn inspect(
        &self,
        path: &Path,
        _format: FormatKind,
    ) -> Result<(Vec<MetadataEntry>, Vec<String>), CoreError> {
        let mut entries = Vec::new();
        let mut warnings = Vec::new();

        let raw_bytes = fs::read(path)?;
        if count_subslice(&raw_bytes, b"%%EOF") > 1 {
            warnings.push(INCREMENTAL_UPDATE_WARNING.to_string());
        }

        let doc = Document::load(path)
            .map_err(|e| CoreError::ParseError(format!("Failed to load PDF: {e}")))?;

        // Inspect Trailer /Info dictionary
        if let Ok(info_obj) = doc.trailer.get(b"Info") {
            let resolved = match info_obj {
                Object::Reference(id) => doc.get_object(*id).ok(),
                other => Some(other),
            };
            if let Some(Object::Dictionary(info_dict)) = resolved {
                for (key, value) in info_dict.iter() {
                    let key_str = decode_pdf_bytes(key);
                    let val_str = format_pdf_value(&doc, value, 0);
                    entries.push(MetadataEntry::new(
                        format!("PDF:{key_str}"),
                        val_str,
                        "PDF Info",
                        classify_risk(&key_str),
                        true,
                    ));
                }
            }
        }

        // Inspect Catalog /Metadata stream (XMP)
        if let Ok(catalog) = doc.catalog() {
            if let Ok(meta_obj) = catalog.get(b"Metadata") {
                let resolved = match meta_obj {
                    Object::Reference(id) => doc.get_object(*id).ok(),
                    other => Some(other),
                };
                if let Some(Object::Stream(stream)) = resolved {
                    let len = stream.content.len();
                    entries.push(MetadataEntry::new(
                        "PDF:XMP_Metadata",
                        format!("XMP stream ({len} bytes)"),
                        "XMP",
                        RiskLevel::High,
                        true,
                    ));
                }
            }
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
        let (before_entries, warnings) = self.inspect(input, format)?;

        if opts.dry_run {
            let removed_count = before_entries
                .iter()
                .filter(|e| opts.will_remove_entry(e))
                .count();
            let remaining_entries = before_entries
                .into_iter()
                .filter(|e| !opts.will_remove_entry(e))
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

        let mut doc = Document::load(input)
            .map_err(|e| CoreError::ParseError(format!("Failed to load PDF: {e}")))?;

        // Selectively filter /Info dictionary from trailer
        let remove_info = match doc.trailer.get_mut(b"Info") {
            Ok(Object::Reference(info_id)) => {
                let info_id = *info_id;
                let should_remove = match doc.objects.get_mut(&info_id) {
                    Some(Object::Dictionary(dict)) => {
                        filter_info_dict(dict, opts);
                        dict.is_empty()
                    }
                    _ => true,
                };
                if should_remove {
                    Some(Some(info_id))
                } else {
                    None
                }
            }
            Ok(Object::Dictionary(dict)) => {
                filter_info_dict(dict, opts);
                if dict.is_empty() {
                    Some(None)
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(info_id_opt) = remove_info {
            doc.trailer.remove(b"Info");
            if let Some(info_id) = info_id_opt {
                doc.objects.remove(&info_id);
            }
        }

        // Handle /Metadata (XMP) in root catalog
        let keep_xmp = opts.should_keep("PDF:XMP_Metadata");
        let mut kept_meta_id: Option<ObjectId> = None;
        if keep_xmp {
            if let Ok(catalog) = doc.catalog() {
                if let Ok(Object::Reference(id)) = catalog.get(b"Metadata") {
                    kept_meta_id = Some(*id);
                }
            }
        } else {
            let mut meta_ref: Option<ObjectId> = None;
            if let Ok(catalog) = doc.catalog_mut() {
                if let Some(Object::Reference(id)) = catalog.remove(b"Metadata") {
                    meta_ref = Some(id);
                }
            }
            if let Some(id) = meta_ref {
                doc.objects.remove(&id);
            }
        }

        // Remove any remaining orphaned XMP metadata streams (/Type /Metadata, /Subtype /XML)
        let xmp_ids: Vec<ObjectId> = doc
            .objects
            .iter()
            .filter_map(|(&id, obj)| {
                if Some(id) == kept_meta_id {
                    return None;
                }
                if let Object::Stream(stream) = obj {
                    let is_metadata = matches!(
                        stream.dict.get(b"Type").ok().and_then(|o| o.as_name().ok()),
                        Some(b"Metadata")
                    );
                    let is_xml = matches!(
                        stream
                            .dict
                            .get(b"Subtype")
                            .ok()
                            .and_then(|o| o.as_name().ok()),
                        Some(b"XML")
                    );
                    if is_metadata && is_xml {
                        return Some(id);
                    }
                }
                None
            })
            .collect();
        for id in xmp_ids {
            doc.objects.remove(&id);
        }

        // Normalize trailer for clean classic xref serialization:
        // lopdf 0.34 leaves stale /Prev, /XRefStm, /DecodeParms, etc. from
        // PDF 1.5+ cross-reference streams or incremental updates, which causes
        // "Invalid file trailer" when reloading the rewritten PDF.
        for stale_key in [
            b"Prev".as_slice(),
            b"XRefStm",
            b"Type",
            b"W",
            b"Index",
            b"Filter",
            b"DecodeParms",
            b"Length",
            b"DL",
        ] {
            doc.trailer.remove(stale_key);
        }
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;

        let mut out_buf = Vec::new();
        doc.save_to(&mut out_buf)
            .map_err(|e| CoreError::CleanError(format!("Failed to serialize PDF: {e}")))?;

        // Verify the rewritten PDF is valid and reloadable before touching disk
        Document::load_mem(&out_buf).map_err(|e| {
            CoreError::CleanError(format!("Serialized PDF failed verification: {e}"))
        })?;

        write_atomic(output, &out_buf, Some(input))?;

        let (remaining_entries, _after_warnings) = self.inspect(output, format)?;
        let removed_count = before_entries.len().saturating_sub(remaining_entries.len());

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

fn filter_info_dict(dict: &mut lopdf::Dictionary, opts: &CleanOptions) {
    let keys_to_remove: Vec<Vec<u8>> = dict
        .iter()
        .filter_map(|(k, _)| {
            if !opts.should_keep(&format!("PDF:{}", decode_pdf_bytes(k))) {
                Some(k.clone())
            } else {
                None
            }
        })
        .collect();
    for k in keys_to_remove {
        dict.remove(&k);
    }
}

fn count_subslice(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    let mut count = 0;
    let mut i = 0;
    while i + needle.len() <= haystack.len() {
        if &haystack[i..i + needle.len()] == needle {
            count += 1;
            i += needle.len();
        } else {
            i += 1;
        }
    }
    count
}

fn decode_pdf_bytes(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(b"\xFE\xFF") {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&chunk| u16::from_be_bytes(chunk))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn format_pdf_value(doc: &Document, obj: &Object, depth: usize) -> String {
    if depth > 4 {
        return "<nested>".to_string();
    }
    match obj {
        Object::String(bytes, _) | Object::Name(bytes) => decode_pdf_bytes(bytes),
        Object::Integer(i) => i.to_string(),
        Object::Real(f) => f.to_string(),
        Object::Boolean(b) => b.to_string(),
        Object::Null => "null".to_string(),
        Object::Array(items) => {
            let parts: Vec<String> = items
                .iter()
                .map(|item| format_pdf_value(doc, item, depth + 1))
                .collect();
            format!("[{}]", parts.join(", "))
        }
        Object::Reference(id) => match doc.get_object(*id) {
            Ok(target) => format_pdf_value(doc, target, depth + 1),
            Err(_) => format!("ref({} {})", id.0, id.1),
        },
        Object::Dictionary(_) => "<dictionary>".to_string(),
        Object::Stream(stream) => format!("<stream {} bytes>", stream.content.len()),
    }
}
