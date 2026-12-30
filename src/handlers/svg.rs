use crate::core::atomic::write_atomic;
use crate::core::handler::MetadataHandler;
use crate::core::model::{
    classify_risk, CleanOptions, CleanReport, CoreError, FormatKind, MetadataEntry, RiskLevel,
};
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, Writer};
use std::fs;
use std::io::Cursor;
use std::path::Path;

pub struct SvgHandler;

impl MetadataHandler for SvgHandler {
    fn detect(&self, path: &Path, header: &[u8]) -> Option<FormatKind> {
        let text = String::from_utf8_lossy(header);
        let text = text.trim_start_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}');
        let lower = text.to_ascii_lowercase();
        if !lower.contains("<svg") {
            return None;
        }
        let extension_is_svg = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"));
        let valid_prefix = ["<?xml", "<!--", "<!doctype svg", "<svg"]
            .iter()
            .any(|prefix| lower.starts_with(prefix));
        (extension_is_svg || valid_prefix).then_some(FormatKind::Svg)
    }

    fn inspect(
        &self,
        path: &Path,
        format: FormatKind,
    ) -> Result<(Vec<MetadataEntry>, Vec<String>), CoreError> {
        if format != FormatKind::Svg {
            return Err(CoreError::UnsupportedFormat(format.to_string()));
        }
        let bytes = fs::read(path)?;
        let xml = String::from_utf8_lossy(&bytes);
        let mut reader = Reader::from_str(&xml);
        reader.config_mut().trim_text(true);
        let mut entries = Vec::new();
        let mut warnings = Vec::new();
        let mut stack: Vec<(String, bool, String, bool)> = Vec::new();
        let mut metadata_seen = false;
        let mut rdf_seen = false;

        loop {
            match reader.read_event() {
                Ok(Event::Start(e)) => {
                    let full = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                    let local = local_name(&full).to_string();
                    let in_metadata = full == "metadata" || stack.iter().any(|item| item.3);
                    if full == "metadata" {
                        metadata_seen = true;
                    }
                    if in_metadata && (full == "rdf:RDF" || local == "RDF") {
                        rdf_seen = true;
                    }
                    if let Some(parent) = stack.last_mut() {
                        parent.1 = true;
                    }
                    add_editor_element(&full, &mut entries);
                    add_editor_attributes(&e, &mut entries);
                    stack.push((full, false, String::new(), in_metadata));
                }
                Ok(Event::Empty(e)) => {
                    let full = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                    let local = local_name(&full).to_string();
                    let in_metadata = full == "metadata" || stack.iter().any(|item| item.3);
                    if full == "metadata" {
                        metadata_seen = true;
                    }
                    if in_metadata && (full == "rdf:RDF" || local == "RDF") {
                        rdf_seen = true;
                    }
                    if let Some(parent) = stack.last_mut() {
                        parent.1 = true;
                    }
                    add_editor_element(&full, &mut entries);
                    add_editor_attributes(&e, &mut entries);
                    if in_metadata && is_dc_or_cc(&full) {
                        entries.push(MetadataEntry::new(
                            format!("SVG:dc:{}", local),
                            "",
                            "SVG Metadata",
                            classify_risk(&full),
                            true,
                        ));
                    }
                }
                Ok(Event::Text(e)) => {
                    if let Some(top) = stack.last_mut() {
                        if !top.1 {
                            let value = e.unescape().map(|s| s.into_owned()).unwrap_or_else(|_| {
                                String::from_utf8_lossy(e.as_ref()).into_owned()
                            });
                            top.2.push_str(&value);
                        }
                    }
                }
                Ok(Event::CData(e)) => {
                    if let Some(top) = stack.last_mut() {
                        if !top.1 {
                            top.2.push_str(&String::from_utf8_lossy(e.as_ref()));
                        }
                    }
                }
                Ok(Event::Comment(e)) => {
                    let value = String::from_utf8_lossy(e.as_ref());
                    entries.push(MetadataEntry::new(
                        "SVG:Comment",
                        truncate(&value, 160),
                        "SVG Comment",
                        RiskLevel::High,
                        true,
                    ));
                }
                Ok(Event::End(_)) => {
                    if let Some((full, has_child, value, in_metadata)) = stack.pop() {
                        if in_metadata && !has_child && is_dc_or_cc(&full) {
                            let value = value.trim();
                            if !value.is_empty() {
                                entries.push(MetadataEntry::new(
                                    format!("SVG:dc:{}", local_name(&full)),
                                    value,
                                    "SVG Metadata",
                                    classify_risk(&full),
                                    true,
                                ));
                            }
                        }
                    }
                }
                Ok(Event::Eof) => break,
                Err(err) => {
                    warnings.push(format!("SVG XML parse warning: {err}"));
                    break;
                }
                _ => {}
            }
        }
        if metadata_seen {
            entries.push(MetadataEntry::new(
                "SVG:metadata",
                if rdf_seen {
                    "SVG metadata (RDF)"
                } else {
                    "SVG metadata block"
                },
                "SVG Metadata",
                RiskLevel::Medium,
                true,
            ));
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
            let removed_count = before_entries
                .iter()
                .filter(|entry| opts.will_remove_entry(entry))
                .count();
            let remaining_entries = before_entries
                .into_iter()
                .filter(|entry| !opts.will_remove_entry(entry))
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
        if format != FormatKind::Svg {
            return Err(CoreError::UnsupportedFormat(format.to_string()));
        }

        let bytes = fs::read(input)?;
        let xml = String::from_utf8_lossy(&bytes);
        let preserve_metadata = opts.should_keep("SVG:metadata")
            || opts.keep_keys.iter().any(|key| key.starts_with("SVG:dc:"));
        let mut reader = Reader::from_str(&xml);
        let mut writer = Writer::new(Cursor::new(Vec::new()));
        let mut skip_depth = 0usize;
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                    if skip_depth > 0 {
                        skip_depth += 1;
                    } else if (name == "metadata" && !preserve_metadata)
                        || (is_editor_element(&name) && !opts.should_keep(&editor_key(&name)))
                    {
                        skip_depth = 1;
                    } else {
                        let filtered = filter_attributes(&e, &reader, opts)?;
                        writer
                            .write_event(Event::Start(filtered))
                            .map_err(|err| CoreError::CleanError(err.to_string()))?;
                    }
                }
                Ok(Event::Empty(e)) => {
                    let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                    if skip_depth == 0
                        && !(name == "metadata" && !preserve_metadata)
                        && !(is_editor_element(&name) && !opts.should_keep(&editor_key(&name)))
                    {
                        let filtered = filter_attributes(&e, &reader, opts)?;
                        writer
                            .write_event(Event::Empty(filtered))
                            .map_err(|err| CoreError::CleanError(err.to_string()))?;
                    }
                }
                Ok(Event::End(e)) => {
                    if skip_depth > 0 {
                        skip_depth -= 1;
                    } else {
                        writer
                            .write_event(Event::End(e.into_owned()))
                            .map_err(|err| CoreError::CleanError(err.to_string()))?;
                    }
                }
                Ok(Event::Comment(e)) => {
                    if skip_depth == 0 && opts.should_keep("SVG:Comment") {
                        writer
                            .write_event(Event::Comment(e.into_owned()))
                            .map_err(|err| CoreError::CleanError(err.to_string()))?;
                    }
                }
                Ok(Event::Eof) => break,
                Ok(event) if skip_depth == 0 => {
                    writer
                        .write_event(event.into_owned())
                        .map_err(|err| CoreError::CleanError(err.to_string()))?;
                }
                Ok(_) => {}
                Err(err) => {
                    warnings.push(format!("SVG XML clean warning: {err}"));
                    return Err(CoreError::CleanError(err.to_string()));
                }
            }
            buf.clear();
        }
        let out_buf = writer.into_inner().into_inner();
        write_atomic(output, &out_buf, Some(input))?;
        let (remaining_entries, inspect_warnings) = self.inspect(output, format)?;
        warnings.extend(inspect_warnings);
        let removed_count = before_entries
            .iter()
            .filter(|before| {
                !remaining_entries
                    .iter()
                    .any(|after| before.key == after.key && before.value == after.value)
            })
            .count();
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

fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn is_dc_or_cc(name: &str) -> bool {
    name.starts_with("dc:") || name.starts_with("cc:")
}

fn is_editor_element(name: &str) -> bool {
    name.starts_with("inkscape:") || name.starts_with("sodipodi:")
}

fn editor_key(name: &str) -> String {
    format!(
        "SVG:{}:{}",
        name.split_once(':').map_or("", |(prefix, _)| prefix),
        local_name(name)
    )
}

fn add_editor_element(name: &str, entries: &mut Vec<MetadataEntry>) {
    if is_editor_element(name) {
        let key = editor_key(name);
        entries.push(MetadataEntry::new(
            key.clone(),
            name,
            "SVG Editor Metadata",
            classify_risk(&key),
            true,
        ));
    }
}

fn add_editor_attributes(element: &BytesStart<'_>, entries: &mut Vec<MetadataEntry>) {
    for attr in element.attributes().with_checks(false).flatten() {
        let name = String::from_utf8_lossy(attr.key.as_ref()).into_owned();
        if is_editor_element(&name) {
            let key = format!("SVG:attr:{name}");
            let value = String::from_utf8_lossy(attr.value.as_ref()).into_owned();
            entries.push(MetadataEntry::new(
                key.clone(),
                value,
                "SVG Editor Metadata",
                classify_risk(&key),
                true,
            ));
        }
    }
}

fn filter_attributes(
    element: &BytesStart<'_>,
    reader: &Reader<&[u8]>,
    opts: &CleanOptions,
) -> Result<BytesStart<'static>, CoreError> {
    let name = String::from_utf8_lossy(element.name().as_ref()).into_owned();
    let mut output = BytesStart::new(name);
    for attr in element.attributes().with_checks(false) {
        let attr = attr.map_err(|err| CoreError::CleanError(err.to_string()))?;
        let key = String::from_utf8_lossy(attr.key.as_ref()).into_owned();
        if is_editor_element(&key) && !opts.should_keep(&format!("SVG:attr:{key}")) {
            continue;
        }
        let value = attr
            .decode_and_unescape_value(reader.decoder())
            .map_err(|err| CoreError::CleanError(err.to_string()))?;
        output.push_attribute((key.as_str(), value.as_ref()));
    }
    Ok(output)
}

fn truncate(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let result: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{result}…")
    } else {
        result
    }
}
