use crate::core::atomic::write_atomic;
use crate::core::handler::MetadataHandler;
use crate::core::model::{
    classify_risk, CleanOptions, CleanReport, CoreError, FormatKind, MetadataEntry, RiskLevel,
};
use img_parts::jpeg::{markers, Jpeg};
use img_parts::png::Png;
use img_parts::webp::WebP;
use img_parts::{Bytes, ImageEXIF};
use std::fs;
use std::path::Path;

const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/";
const ICC_HEADER: &[u8] = b"ICC_PROFILE\0";
const EXIF_HEADER: &[u8] = b"Exif\0\0";
const PREVIEW_MAX_CHARS: usize = 120;

pub struct ImageHandler;

impl MetadataHandler for ImageHandler {
    fn detect(&self, _path: &Path, header: &[u8]) -> Option<FormatKind> {
        let kind = infer::get(header)?;
        match kind.mime_type() {
            "image/jpeg" => Some(FormatKind::Jpeg),
            "image/png" => Some(FormatKind::Png),
            "image/webp" => Some(FormatKind::WebP),
            _ => None,
        }
    }

    fn inspect(
        &self,
        path: &Path,
        format: FormatKind,
    ) -> Result<(Vec<MetadataEntry>, Vec<String>), CoreError> {
        let data = fs::read(path)?;
        let bytes = Bytes::from(data);

        match format {
            FormatKind::Jpeg => inspect_jpeg(bytes),
            FormatKind::Png => inspect_png(bytes),
            FormatKind::WebP => inspect_webp(bytes),
            other => Err(CoreError::UnsupportedFormat(other.to_string())),
        }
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

        let data = fs::read(input)?;
        let bytes = Bytes::from(data);
        let mut out_buf = Vec::with_capacity(bytes.len());

        match format {
            FormatKind::Jpeg => clean_jpeg(bytes, opts.keep_orientation, &mut out_buf)?,
            FormatKind::Png => clean_png(bytes, &mut out_buf)?,
            FormatKind::WebP => clean_webp(bytes, &mut out_buf)?,
            other => return Err(CoreError::UnsupportedFormat(other.to_string())),
        }

        write_atomic(output, &out_buf, Some(input))?;

        let (remaining_entries, post_warnings) = self.inspect(output, format)?;
        warnings.extend(post_warnings);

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

fn inspect_jpeg(bytes: Bytes) -> Result<(Vec<MetadataEntry>, Vec<String>), CoreError> {
    let jpeg =
        Jpeg::from_bytes(bytes).map_err(|e| CoreError::ParseError(format!("JPEG parse: {e}")))?;

    let mut entries = Vec::new();
    let mut warnings = Vec::new();

    if let Some(exif_bytes) = jpeg.exif() {
        parse_exif_entries(&exif_bytes, &mut entries, &mut warnings);
    }

    for seg in jpeg.segments() {
        let contents = seg.contents();
        match seg.marker() {
            markers::APP1 => {
                if contents.starts_with(XMP_HEADER) {
                    entries.push(MetadataEntry::new(
                        "XMP:Packet",
                        format!("[{} bytes]", contents.len()),
                        "XMP",
                        RiskLevel::Medium,
                        true,
                    ));
                }
            }
            markers::APP2 => {
                if contents.starts_with(ICC_HEADER) {
                    entries.push(MetadataEntry::new(
                        "ICC:Profile",
                        format!("[{} bytes]", contents.len()),
                        "ICC",
                        RiskLevel::Low,
                        false,
                    ));
                }
            }
            markers::APP13 => {
                entries.push(MetadataEntry::new(
                    "IPTC:Photoshop/APP13",
                    format!("[{} bytes]", contents.len()),
                    "IPTC",
                    RiskLevel::Medium,
                    true,
                ));
            }
            markers::COM => {
                let preview = truncate_chars(&String::from_utf8_lossy(contents), PREVIEW_MAX_CHARS);
                entries.push(MetadataEntry::new(
                    "JPEG:Comment",
                    preview,
                    "Comment",
                    RiskLevel::High,
                    true,
                ));
            }
            _ => {}
        }
    }

    Ok((entries, warnings))
}

fn inspect_png(bytes: Bytes) -> Result<(Vec<MetadataEntry>, Vec<String>), CoreError> {
    let png =
        Png::from_bytes(bytes).map_err(|e| CoreError::ParseError(format!("PNG parse: {e}")))?;

    let mut entries = Vec::new();
    let mut warnings = Vec::new();

    if let Some(exif_bytes) = png.exif() {
        parse_exif_entries(&exif_bytes, &mut entries, &mut warnings);
    }

    for chunk in png.chunks() {
        let contents = chunk.contents();
        match &chunk.kind() {
            b"tEXt" => {
                let (keyword, value_bytes) = split_null(contents);
                let value =
                    truncate_chars(&String::from_utf8_lossy(value_bytes), PREVIEW_MAX_CHARS);
                entries.push(MetadataEntry::new(
                    format!("PNG:tEXt:{keyword}"),
                    value,
                    "PNG Text",
                    classify_risk(&format!("text:{keyword}")),
                    true,
                ));
            }
            b"iTXt" => {
                let (keyword, rest) = split_null(contents);
                let value = parse_itxt_preview(rest);
                entries.push(MetadataEntry::new(
                    format!("PNG:iTXt:{keyword}"),
                    value,
                    "PNG Text",
                    classify_risk(&format!("text:{keyword}")),
                    true,
                ));
            }
            b"zTXt" => {
                let (keyword, rest) = split_null(contents);
                let value = format!("[compressed {} bytes]", rest.len());
                entries.push(MetadataEntry::new(
                    format!("PNG:zTXt:{keyword}"),
                    value,
                    "PNG Text",
                    classify_risk(&format!("text:{keyword}")),
                    true,
                ));
            }
            b"tIME" => {
                entries.push(MetadataEntry::new(
                    "PNG:tIME",
                    format_png_time(contents),
                    "Timestamp",
                    RiskLevel::Medium,
                    true,
                ));
            }
            b"pHYs" => {
                entries.push(MetadataEntry::new(
                    "PNG:pHYs",
                    format!("[{} bytes]", contents.len()),
                    "Display",
                    RiskLevel::Low,
                    false,
                ));
            }
            b"iCCP" => {
                entries.push(MetadataEntry::new(
                    "ICC:Profile",
                    format!("[{} bytes]", contents.len()),
                    "ICC",
                    RiskLevel::Low,
                    false,
                ));
            }
            _ => {}
        }
    }

    Ok((entries, warnings))
}

fn inspect_webp(bytes: Bytes) -> Result<(Vec<MetadataEntry>, Vec<String>), CoreError> {
    let webp =
        WebP::from_bytes(bytes).map_err(|e| CoreError::ParseError(format!("WebP parse: {e}")))?;

    let mut entries = Vec::new();
    let mut warnings = Vec::new();

    if let Some(exif_bytes) = webp.exif() {
        parse_exif_entries(&exif_bytes, &mut entries, &mut warnings);
    }

    for chunk in webp.chunks() {
        if &chunk.id() == b"XMP " {
            entries.push(MetadataEntry::new(
                "XMP:Packet",
                format!("[{} bytes]", chunk.content().len()),
                "XMP",
                RiskLevel::Medium,
                true,
            ));
        }
    }

    Ok((entries, warnings))
}

fn clean_jpeg(bytes: Bytes, keep_orientation: bool, out_buf: &mut Vec<u8>) -> Result<(), CoreError> {
    let mut jpeg =
        Jpeg::from_bytes(bytes).map_err(|e| CoreError::ParseError(format!("JPEG parse: {e}")))?;

    let orientation = if keep_orientation {
        jpeg.exif().and_then(|raw| extract_orientation(&raw))
    } else {
        None
    };

    jpeg.set_exif(None);
    jpeg.segments_mut()
        .retain(|seg| !matches!(seg.marker(), markers::APP1 | markers::APP13 | markers::COM));

    if let Some(ori) = orientation {
        if (2..=8).contains(&ori) {
            jpeg.set_exif(Some(Bytes::from(build_minimal_orientation_exif(ori))));
        }
    }

    jpeg.encoder()
        .write_to(out_buf)
        .map_err(|e| CoreError::CleanError(format!("JPEG encode: {e}")))?;

    Ok(())
}

fn clean_png(bytes: Bytes, out_buf: &mut Vec<u8>) -> Result<(), CoreError> {
    let mut png =
        Png::from_bytes(bytes).map_err(|e| CoreError::ParseError(format!("PNG parse: {e}")))?;

    png.set_exif(None);
    png.chunks_mut().retain(|chunk| {
        !matches!(
            &chunk.kind(),
            b"tEXt" | b"iTXt" | b"zTXt" | b"tIME" | b"eXIf"
        )
    });

    png.encoder()
        .write_to(out_buf)
        .map_err(|e| CoreError::CleanError(format!("PNG encode: {e}")))?;

    Ok(())
}

fn clean_webp(bytes: Bytes, out_buf: &mut Vec<u8>) -> Result<(), CoreError> {
    let mut webp =
        WebP::from_bytes(bytes).map_err(|e| CoreError::ParseError(format!("WebP parse: {e}")))?;

    webp.set_exif(None);
    webp.chunks_mut()
        .retain(|chunk| !matches!(&chunk.id(), b"XMP " | b"EXIF"));

    webp.encoder()
        .write_to(out_buf)
        .map_err(|e| CoreError::CleanError(format!("WebP encode: {e}")))?;

    Ok(())
}

fn parse_exif_entries(
    exif_bytes: &[u8],
    entries: &mut Vec<MetadataEntry>,
    warnings: &mut Vec<String>,
) {
    let raw = exif_bytes.strip_prefix(EXIF_HEADER).unwrap_or(exif_bytes);

    match exif::Reader::new().read_raw(raw.to_vec()) {
        Ok(exif_data) => {
            for field in exif_data.fields() {
                let tag_name = field.tag.to_string();
                let value = field.display_value().with_unit(&exif_data).to_string();
                let (risk, will_remove) = if field.tag == exif::Tag::Orientation {
                    (RiskLevel::Low, false)
                } else {
                    (classify_risk(&tag_name), true)
                };
                entries.push(MetadataEntry::new(
                    format!("EXIF:{tag_name}"),
                    value,
                    "EXIF",
                    risk,
                    will_remove,
                ));
            }
        }
        Err(e) => {
            warnings.push(format!("Failed to parse EXIF data: {e}"));
            entries.push(MetadataEntry::new(
                "EXIF:Raw",
                format!("[unparseable EXIF, {} bytes]", exif_bytes.len()),
                "EXIF",
                RiskLevel::High,
                true,
            ));
        }
    }
}

fn extract_orientation(exif_bytes: &[u8]) -> Option<u16> {
    let raw = exif_bytes.strip_prefix(EXIF_HEADER).unwrap_or(exif_bytes);
    let exif_data = exif::Reader::new().read_raw(raw.to_vec()).ok()?;
    let field = exif_data.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?;
    let val = field.value.get_uint(0)?;
    u16::try_from(val).ok().filter(|&v| (1..=8).contains(&v))
}

/// Builds a minimal little-endian TIFF/EXIF block containing only the Orientation tag (0x0112).
fn build_minimal_orientation_exif(orientation: u16) -> Vec<u8> {
    let mut buf = Vec::with_capacity(26);
    // TIFF header: little-endian ("II"), magic 42, IFD0 offset 8
    buf.extend_from_slice(b"II");
    buf.extend_from_slice(&42u16.to_le_bytes());
    buf.extend_from_slice(&8u32.to_le_bytes());
    // IFD0: 1 entry
    buf.extend_from_slice(&1u16.to_le_bytes());
    // Entry: tag=0x0112 (Orientation), type=3 (SHORT), count=1, value=orientation (padded to 4 bytes)
    buf.extend_from_slice(&0x0112u16.to_le_bytes());
    buf.extend_from_slice(&3u16.to_le_bytes());
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(&orientation.to_le_bytes());
    buf.extend_from_slice(&[0u8, 0u8]);
    // Next IFD offset: 0 (none)
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf
}

fn split_null(data: &[u8]) -> (String, &[u8]) {
    if let Some(pos) = data.iter().position(|&b| b == 0) {
        let keyword = String::from_utf8_lossy(&data[..pos]).into_owned();
        (keyword, &data[pos + 1..])
    } else {
        (String::from_utf8_lossy(data).into_owned(), &[])
    }
}

fn parse_itxt_preview(rest: &[u8]) -> String {
    // iTXt after keyword\0: compression_flag (1), compression_method (1), language_tag\0, translated_keyword\0, text
    if rest.len() < 2 {
        return String::new();
    }
    let compression_flag = rest[0];
    let after_flags = &rest[2..];
    let Some(lang_end) = after_flags.iter().position(|&b| b == 0) else {
        return format!("[{} bytes]", rest.len());
    };
    let after_lang = &after_flags[lang_end + 1..];
    let Some(trans_end) = after_lang.iter().position(|&b| b == 0) else {
        return format!("[{} bytes]", rest.len());
    };
    let text_bytes = &after_lang[trans_end + 1..];

    if compression_flag != 0 {
        format!("[compressed {} bytes]", text_bytes.len())
    } else {
        truncate_chars(&String::from_utf8_lossy(text_bytes), PREVIEW_MAX_CHARS)
    }
}

fn format_png_time(contents: &[u8]) -> String {
    if contents.len() == 7 {
        let year = u16::from_be_bytes([contents[0], contents[1]]);
        let month = contents[2];
        let day = contents[3];
        let hour = contents[4];
        let minute = contents[5];
        let second = contents[6];
        format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
    } else {
        format!("[{} bytes]", contents.len())
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}
