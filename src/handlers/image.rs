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
            let removed_count = before_entries
                .iter()
                .filter(|e| opts.will_remove_entry(e))
                .count();
            let remaining_entries = before_entries
                .into_iter()
                .filter(|e| !opts.will_remove_entry(e))
                .map(|mut e| {
                    e.will_remove = false;
                    e
                })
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
            FormatKind::Jpeg => clean_jpeg(bytes, opts, &mut out_buf)?,
            FormatKind::Png => clean_png(bytes, opts, &mut out_buf)?,
            FormatKind::WebP => clean_webp(bytes, opts, &mut out_buf)?,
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

fn clean_jpeg(bytes: Bytes, opts: &CleanOptions, out_buf: &mut Vec<u8>) -> Result<(), CoreError> {
    let mut jpeg =
        Jpeg::from_bytes(bytes).map_err(|e| CoreError::ParseError(format!("JPEG parse: {e}")))?;

    let filtered_exif = jpeg.exif().and_then(|raw| filter_exif_bytes(&raw, opts));

    let keep_xmp = opts.should_keep("XMP:Packet");
    let keep_iptc = opts.should_keep("IPTC:Photoshop/APP13");
    let keep_comment = opts.should_keep("JPEG:Comment");

    jpeg.segments_mut().retain(|seg| match seg.marker() {
        markers::APP1 => keep_xmp && seg.contents().starts_with(XMP_HEADER),
        markers::APP13 => keep_iptc,
        markers::COM => keep_comment,
        _ => true,
    });

    if let Some(exif_bytes) = filtered_exif {
        jpeg.set_exif(Some(Bytes::from(exif_bytes)));
    }

    jpeg.encoder()
        .write_to(out_buf)
        .map_err(|e| CoreError::CleanError(format!("JPEG encode: {e}")))?;

    Ok(())
}

fn clean_png(bytes: Bytes, opts: &CleanOptions, out_buf: &mut Vec<u8>) -> Result<(), CoreError> {
    let mut png =
        Png::from_bytes(bytes).map_err(|e| CoreError::ParseError(format!("PNG parse: {e}")))?;

    let filtered_exif = png.exif().and_then(|raw| filter_exif_bytes(&raw, opts));

    png.chunks_mut().retain(|chunk| match &chunk.kind() {
        b"tEXt" => {
            let (keyword, _) = split_null(chunk.contents());
            opts.should_keep(&format!("PNG:tEXt:{keyword}"))
        }
        b"iTXt" => {
            let (keyword, _) = split_null(chunk.contents());
            opts.should_keep(&format!("PNG:iTXt:{keyword}"))
        }
        b"zTXt" => {
            let (keyword, _) = split_null(chunk.contents());
            opts.should_keep(&format!("PNG:zTXt:{keyword}"))
        }
        b"tIME" => opts.should_keep("PNG:tIME"),
        b"eXIf" => false,
        _ => true,
    });

    if let Some(exif_bytes) = filtered_exif {
        png.set_exif(Some(Bytes::from(exif_bytes)));
    }

    png.encoder()
        .write_to(out_buf)
        .map_err(|e| CoreError::CleanError(format!("PNG encode: {e}")))?;

    Ok(())
}

fn clean_webp(bytes: Bytes, opts: &CleanOptions, out_buf: &mut Vec<u8>) -> Result<(), CoreError> {
    let mut webp =
        WebP::from_bytes(bytes).map_err(|e| CoreError::ParseError(format!("WebP parse: {e}")))?;

    let filtered_exif = webp.exif().and_then(|raw| filter_exif_bytes(&raw, opts));

    webp.chunks_mut().retain(|chunk| match &chunk.id() {
        b"XMP " => opts.should_keep("XMP:Packet"),
        b"EXIF" => false,
        _ => true,
    });

    if let Some(exif_bytes) = filtered_exif {
        webp.set_exif(Some(Bytes::from(exif_bytes)));
    }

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

struct FilteredEntry {
    tag: u16,
    field_type: u16,
    count: u32,
    inline: [u8; 4],
    ext_data: Option<Vec<u8>>,
}

const TAG_ORIENTATION: u16 = 0x0112;
const TAG_EXIF_IFD: u16 = 0x8769;
const TAG_GPS_IFD: u16 = 0x8825;
const TAG_INTEROP_IFD: u16 = 0xA005;

fn filter_exif_bytes(exif_bytes: &[u8], opts: &CleanOptions) -> Option<Vec<u8>> {
    let raw = exif_bytes.strip_prefix(EXIF_HEADER).unwrap_or(exif_bytes);

    if exif::Reader::new().read_raw(raw.to_vec()).is_err() {
        return opts.should_keep("EXIF:Raw").then(|| raw.to_vec());
    }

    if raw.len() < 8 {
        return None;
    }

    let le = match &raw[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };

    if read_u16(raw, 2, le)? != 42 {
        return None;
    }

    let ifd0_offset = read_u32(raw, 4, le)? as usize;

    let mut ifd0_entries = Vec::new();
    let mut exif_ifd_offset = None;
    let mut gps_ifd_offset = None;

    parse_and_filter_ifd(
        raw,
        ifd0_offset,
        le,
        exif::Context::Tiff,
        true,
        opts,
        &mut ifd0_entries,
        |tag, off| match tag {
            TAG_EXIF_IFD => exif_ifd_offset = Some(off),
            TAG_GPS_IFD => gps_ifd_offset = Some(off),
            _ => {}
        },
    );

    let mut exif_entries = Vec::new();
    let mut interop_ifd_offset = None;
    if let Some(off) = exif_ifd_offset {
        parse_and_filter_ifd(
            raw,
            off,
            le,
            exif::Context::Tiff,
            false,
            opts,
            &mut exif_entries,
            |tag, sub_off| {
                if tag == TAG_INTEROP_IFD {
                    interop_ifd_offset = Some(sub_off);
                }
            },
        );
    }

    let mut interop_entries = Vec::new();
    if let Some(off) = interop_ifd_offset {
        parse_and_filter_ifd(
            raw,
            off,
            le,
            exif::Context::Interop,
            false,
            opts,
            &mut interop_entries,
            |_, _| {},
        );
    }

    let mut gps_entries = Vec::new();
    if let Some(off) = gps_ifd_offset {
        parse_and_filter_ifd(
            raw,
            off,
            le,
            exif::Context::Gps,
            false,
            opts,
            &mut gps_entries,
            |_, _| {},
        );
    }

    let has_interop = !interop_entries.is_empty();
    if has_interop {
        exif_entries.push(pointer_entry(TAG_INTEROP_IFD));
    }

    let has_exif = !exif_entries.is_empty();
    if has_exif {
        ifd0_entries.push(pointer_entry(TAG_EXIF_IFD));
    }

    let has_gps = !gps_entries.is_empty();
    if has_gps {
        ifd0_entries.push(pointer_entry(TAG_GPS_IFD));
    }

    if ifd0_entries.is_empty() {
        return None;
    }

    ifd0_entries.sort_by_key(|e| e.tag);
    exif_entries.sort_by_key(|e| e.tag);
    interop_entries.sort_by_key(|e| e.tag);
    gps_entries.sort_by_key(|e| e.tag);

    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(if le { b"II" } else { b"MM" });
    write_u16(&mut buf, 42, le);
    write_u32(&mut buf, 8, le);

    let (ifd0_pos, ifd0_ptrs) = write_ifd(&mut buf, &ifd0_entries, le)?;

    if has_exif {
        let (exif_pos, exif_ptrs) = write_ifd(&mut buf, &exif_entries, le)?;
        patch_pointer(&mut buf, &ifd0_ptrs, TAG_EXIF_IFD, exif_pos, le)?;

        if has_interop {
            let (interop_pos, _) = write_ifd(&mut buf, &interop_entries, le)?;
            patch_pointer(&mut buf, &exif_ptrs, TAG_INTEROP_IFD, interop_pos, le)?;
        }
    }

    if has_gps {
        let (gps_pos, _) = write_ifd(&mut buf, &gps_entries, le)?;
        patch_pointer(&mut buf, &ifd0_ptrs, TAG_GPS_IFD, gps_pos, le)?;
    }

    debug_assert_eq!(ifd0_pos, 8);
    Some(buf)
}

#[allow(clippy::too_many_arguments)]
fn parse_and_filter_ifd(
    raw: &[u8],
    offset: usize,
    le: bool,
    context: exif::Context,
    is_ifd0: bool,
    opts: &CleanOptions,
    out: &mut Vec<FilteredEntry>,
    mut on_pointer: impl FnMut(u16, usize),
) {
    let Some(count) = read_u16(raw, offset, le) else {
        return;
    };

    for i in 0..usize::from(count) {
        let Some(entry_off) = offset.checked_add(2 + i * 12) else {
            break;
        };
        let Some(tag) = read_u16(raw, entry_off, le) else {
            break;
        };
        let Some(field_type) = read_u16(raw, entry_off + 2, le) else {
            break;
        };
        let Some(field_count) = read_u32(raw, entry_off + 4, le) else {
            break;
        };
        let Some(inline_slice) = raw.get(entry_off + 8..entry_off + 12) else {
            break;
        };
        let mut inline = [0u8; 4];
        inline.copy_from_slice(inline_slice);

        // Handle sub-IFD pointer tags separately; never copy raw pointers verbatim.
        if (is_ifd0 && matches!(tag, TAG_EXIF_IFD | TAG_GPS_IFD))
            || (!is_ifd0 && context == exif::Context::Tiff && tag == TAG_INTEROP_IFD)
        {
            if field_count == 1 && matches!(field_type, 4 | 13) {
                let sub_off = read_u32(&inline, 0, le).unwrap_or(0) as usize;
                if sub_off >= 8 && sub_off < raw.len() {
                    on_pointer(tag, sub_off);
                }
            }
            continue;
        }

        let key = format!("EXIF:{}", exif::Tag(context, tag));
        let keep = if is_ifd0 && context == exif::Context::Tiff && tag == TAG_ORIENTATION {
            if opts.should_keep(&key) {
                true
            } else if opts.keep_orientation {
                let val = read_u16(&inline, 0, le).unwrap_or(0);
                field_type == 3 && field_count == 1 && (2..=8).contains(&val)
            } else {
                false
            }
        } else {
            opts.should_keep(&key)
        };

        if !keep {
            continue;
        }

        let Some(type_size) = tiff_type_size(field_type) else {
            continue;
        };
        let Some(byte_len) = (field_count as usize).checked_mul(type_size) else {
            continue;
        };

        let ext_data = if byte_len <= 4 {
            None
        } else {
            let val_off = read_u32(&inline, 0, le).unwrap_or(0) as usize;
            let Some(val_end) = val_off.checked_add(byte_len) else {
                continue;
            };
            let Some(slice) = raw.get(val_off..val_end) else {
                continue;
            };
            Some(slice.to_vec())
        };

        out.push(FilteredEntry {
            tag,
            field_type,
            count: field_count,
            inline,
            ext_data,
        });
    }
}

fn pointer_entry(tag: u16) -> FilteredEntry {
    FilteredEntry {
        tag,
        field_type: 4, // LONG
        count: 1,
        inline: [0; 4],
        ext_data: None,
    }
}

/// Serializes an IFD (with next-IFD pointer set to 0) and its out-of-line data.
/// Returns the IFD start offset and `(tag, value_field_offset)` pairs for patching sub-IFD pointers.
fn write_ifd(
    buf: &mut Vec<u8>,
    entries: &[FilteredEntry],
    le: bool,
) -> Option<(usize, Vec<(u16, usize)>)> {
    if !buf.len().is_multiple_of(2) {
        buf.push(0);
    }
    let ifd_offset = buf.len();
    let entry_count = u16::try_from(entries.len()).ok()?;
    let ifd_size = 2 + entries.len() * 12 + 4;
    buf.resize(ifd_offset + ifd_size, 0);

    let mut ext_offsets = Vec::with_capacity(entries.len());
    for entry in entries {
        if let Some(ref ext) = entry.ext_data {
            if !buf.len().is_multiple_of(2) {
                buf.push(0);
            }
            let off = u32::try_from(buf.len()).ok()?;
            buf.extend_from_slice(ext);
            ext_offsets.push(Some(off));
        } else {
            ext_offsets.push(None);
        }
    }

    let mut ptr_positions = Vec::new();
    write_u16_at(buf, ifd_offset, entry_count, le);
    for (i, entry) in entries.iter().enumerate() {
        let e_off = ifd_offset + 2 + i * 12;
        write_u16_at(buf, e_off, entry.tag, le);
        write_u16_at(buf, e_off + 2, entry.field_type, le);
        write_u32_at(buf, e_off + 4, entry.count, le);
        if let Some(off) = ext_offsets[i] {
            write_u32_at(buf, e_off + 8, off, le);
        } else {
            buf[e_off + 8..e_off + 12].copy_from_slice(&entry.inline);
            if matches!(entry.tag, TAG_EXIF_IFD | TAG_GPS_IFD | TAG_INTEROP_IFD) {
                ptr_positions.push((entry.tag, e_off + 8));
            }
        }
    }
    // Next IFD offset is always 0 so embedded thumbnails (IFD1) are never preserved.
    write_u32_at(buf, ifd_offset + 2 + entries.len() * 12, 0, le);

    Some((ifd_offset, ptr_positions))
}

fn patch_pointer(
    buf: &mut [u8],
    ptr_positions: &[(u16, usize)],
    tag: u16,
    target_offset: usize,
    le: bool,
) -> Option<()> {
    let target = u32::try_from(target_offset).ok()?;
    if let Some((_, pos)) = ptr_positions.iter().find(|(t, _)| *t == tag) {
        write_u32_at(buf, *pos, target, le);
    }
    Some(())
}

fn tiff_type_size(field_type: u16) -> Option<usize> {
    match field_type {
        1 | 2 | 6 | 7 => Some(1),
        3 | 8 => Some(2),
        4 | 9 | 11 | 13 => Some(4),
        5 | 10 | 12 => Some(8),
        _ => None,
    }
}

fn read_u16(data: &[u8], offset: usize, le: bool) -> Option<u16> {
    let bytes: [u8; 2] = data.get(offset..offset + 2)?.try_into().ok()?;
    Some(if le {
        u16::from_le_bytes(bytes)
    } else {
        u16::from_be_bytes(bytes)
    })
}

fn read_u32(data: &[u8], offset: usize, le: bool) -> Option<u32> {
    let bytes: [u8; 4] = data.get(offset..offset + 4)?.try_into().ok()?;
    Some(if le {
        u32::from_le_bytes(bytes)
    } else {
        u32::from_be_bytes(bytes)
    })
}

fn write_u16(buf: &mut Vec<u8>, val: u16, le: bool) {
    if le {
        buf.extend_from_slice(&val.to_le_bytes());
    } else {
        buf.extend_from_slice(&val.to_be_bytes());
    }
}

fn write_u32(buf: &mut Vec<u8>, val: u32, le: bool) {
    if le {
        buf.extend_from_slice(&val.to_le_bytes());
    } else {
        buf.extend_from_slice(&val.to_be_bytes());
    }
}

fn write_u16_at(buf: &mut [u8], offset: usize, val: u16, le: bool) {
    let bytes = if le {
        val.to_le_bytes()
    } else {
        val.to_be_bytes()
    };
    buf[offset..offset + 2].copy_from_slice(&bytes);
}

fn write_u32_at(buf: &mut [u8], offset: usize, val: u32, le: bool) {
    let bytes = if le {
        val.to_le_bytes()
    } else {
        val.to_be_bytes()
    };
    buf[offset..offset + 4].copy_from_slice(&bytes);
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
