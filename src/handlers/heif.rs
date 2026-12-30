use crate::core::atomic::write_atomic;
use crate::core::handler::MetadataHandler;
use crate::core::model::{
    CleanOptions, CleanReport, CoreError, FormatKind, MetadataEntry, RiskLevel,
};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

pub struct HeifHandler;

#[derive(Clone, Debug)]
struct BoxRef {
    start: usize,
    header: usize,
    end: usize,
    kind: [u8; 4],
}

#[derive(Clone, Debug)]
struct Item {
    id: u32,
    item_type: [u8; 4],
    xmp: bool,
}

#[derive(Clone, Debug)]
struct Extent {
    start: usize,
    len: usize,
    item_id: u32,
}

fn boxes(data: &[u8], start: usize, end: usize) -> Result<Vec<BoxRef>, CoreError> {
    let mut result = Vec::new();
    let mut cursor = start;
    while cursor < end {
        if end - cursor < 8 {
            return Err(parse_error("Truncated ISOBMFF box header"));
        }
        let size32 = read_u32(data, cursor).ok_or_else(|| parse_error("Invalid box size"))?;
        let kind: [u8; 4] = data[cursor + 4..cursor + 8].try_into().unwrap();
        let (size, header) = match size32 {
            0 => ((end - cursor) as u64, 8),
            1 => {
                if end - cursor < 16 {
                    return Err(parse_error("Truncated extended ISOBMFF box header"));
                }
                (read_u64(data, cursor + 8).unwrap(), 16)
            }
            size => (u64::from(size), 8),
        };
        if size < header as u64 || size > (end - cursor) as u64 {
            return Err(parse_error("Invalid ISOBMFF box size"));
        }
        let next = cursor + size as usize;
        result.push(BoxRef {
            start: cursor,
            header,
            end: next,
            kind,
        });
        cursor = next;
    }
    Ok(result)
}

fn parse_error(message: &str) -> CoreError {
    CoreError::ParseError(message.to_string())
}

fn read_u16(data: &[u8], pos: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(pos..pos + 2)?.try_into().ok()?))
}

fn read_u32(data: &[u8], pos: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(pos..pos + 4)?.try_into().ok()?))
}

fn read_u64(data: &[u8], pos: usize) -> Option<u64> {
    Some(u64::from_be_bytes(data.get(pos..pos + 8)?.try_into().ok()?))
}

fn push_box(kind: &[u8; 4], payload: &[u8], output: &mut Vec<u8>) -> Result<(), CoreError> {
    let size = payload
        .len()
        .checked_add(8)
        .and_then(|size| u32::try_from(size).ok())
        .ok_or_else(|| parse_error("ISOBMFF box is too large to rewrite"))?;
    output.extend_from_slice(&size.to_be_bytes());
    output.extend_from_slice(kind);
    output.extend_from_slice(payload);
    Ok(())
}

fn children(data: &[u8], parent: &BoxRef, prefix: usize) -> Result<Vec<BoxRef>, CoreError> {
    let start = parent
        .start
        .checked_add(parent.header)
        .and_then(|pos| pos.checked_add(prefix))
        .ok_or_else(|| parse_error("Invalid child box offset"))?;
    if start > parent.end {
        return Err(parse_error("Truncated ISOBMFF parent box"));
    }
    boxes(data, start, parent.end)
}

fn parse_items(data: &[u8], meta: &BoxRef) -> Result<(Vec<Item>, Vec<Extent>), CoreError> {
    let meta_children = children(data, meta, 4)?;
    let idat_start = meta_children
        .iter()
        .find(|child| &child.kind == b"idat")
        .map(|child| child.start + child.header);
    let mut items = Vec::new();

    for iinf in meta_children.iter().filter(|child| &child.kind == b"iinf") {
        let fullbox = iinf.start + iinf.header;
        if iinf.end < fullbox + 6 {
            continue;
        }
        let version = data[fullbox];
        let count_pos = fullbox + 4;
        let (entry_count, mut cursor) = if version == 0 {
            (
                read_u16(data, count_pos).unwrap_or(0) as usize,
                count_pos + 2,
            )
        } else {
            (
                read_u32(data, count_pos).unwrap_or(0) as usize,
                count_pos + 4,
            )
        };
        for _ in 0..entry_count {
            if cursor >= iinf.end {
                break;
            }
            let Some(infe) = boxes(data, cursor, iinf.end)?.first().cloned() else {
                break;
            };
            if &infe.kind == b"infe" {
                if let Some(item) = parse_infe(data, &infe) {
                    items.push(item);
                }
            }
            cursor = infe.end;
        }
    }

    let mut extents = Vec::new();
    for iloc in meta_children.iter().filter(|child| &child.kind == b"iloc") {
        extents.extend(parse_iloc(data, iloc, idat_start, &items)?);
    }
    Ok((items, extents))
}

fn parse_infe(data: &[u8], infe: &BoxRef) -> Option<Item> {
    let fullbox = infe.start.checked_add(infe.header)?;
    let version = *data.get(fullbox)?;
    let fields = fullbox.checked_add(4)?;
    let (id, type_pos) = match version {
        2 => (u32::from(read_u16(data, fields)?), fields + 4),
        3 => (read_u32(data, fields)?, fields + 6),
        _ => return None,
    };
    let item_type: [u8; 4] = data.get(type_pos..type_pos + 4)?.try_into().ok()?;
    let xmp = item_type == *b"mime" && mime_is_xmp(&data[type_pos + 4..infe.end]);
    (item_type == *b"Exif" || xmp).then_some(Item { id, item_type, xmp })
}

fn mime_is_xmp(data: &[u8]) -> bool {
    let Some(item_name_end) = data.iter().position(|byte| *byte == 0) else {
        return false;
    };
    let content_type = data[item_name_end + 1..]
        .split(|byte| *byte == 0)
        .next()
        .unwrap_or_default();
    let content_type = String::from_utf8_lossy(content_type).to_ascii_lowercase();
    content_type.contains("application/rdf+xml") || content_type.contains("xmp")
}

fn parse_iloc(
    data: &[u8],
    iloc: &BoxRef,
    idat_start: Option<usize>,
    items: &[Item],
) -> Result<Vec<Extent>, CoreError> {
    let fullbox = iloc.start + iloc.header;
    if iloc.end < fullbox + 6 {
        return Ok(Vec::new());
    }
    let version = data[fullbox];
    if version > 2 {
        return Ok(Vec::new());
    }
    let size_fields = data[fullbox + 4];
    let offset_size = (size_fields >> 4) as usize;
    let length_size = (size_fields & 0x0f) as usize;
    let size_fields2 = data[fullbox + 5];
    let base_offset_size = (size_fields2 >> 4) as usize;
    let index_size = if version == 1 || version == 2 {
        (size_fields2 & 0x0f) as usize
    } else {
        0
    };
    if [offset_size, length_size, base_offset_size, index_size]
        .into_iter()
        .any(|width| width > 8)
    {
        return Err(parse_error("Unsupported iloc field width"));
    }

    let mut cursor = fullbox + 6;
    let item_count = if version < 2 {
        let count = read_u16(data, cursor).ok_or_else(|| parse_error("Truncated iloc"))?;
        cursor += 2;
        usize::from(count)
    } else {
        let count = read_u32(data, cursor).ok_or_else(|| parse_error("Truncated iloc"))?;
        cursor += 4;
        count as usize
    };
    let mut extents = Vec::new();
    for _ in 0..item_count {
        let item_id = if version < 2 {
            let id = read_u16(data, cursor).ok_or_else(|| parse_error("Truncated iloc item"))?;
            cursor += 2;
            u32::from(id)
        } else {
            let id = read_u32(data, cursor).ok_or_else(|| parse_error("Truncated iloc item"))?;
            cursor += 4;
            id
        };
        let construction_method = if version == 1 || version == 2 {
            let method =
                read_u16(data, cursor).ok_or_else(|| parse_error("Truncated iloc method"))? & 0x0f;
            cursor += 2;
            method
        } else {
            0
        };
        cursor = cursor
            .checked_add(2)
            .ok_or_else(|| parse_error("Invalid iloc offset"))?;
        let base_offset = read_variable(data, &mut cursor, base_offset_size)?;
        let extent_count =
            read_u16(data, cursor).ok_or_else(|| parse_error("Truncated iloc extents"))?;
        cursor += 2;
        for _ in 0..extent_count {
            if version == 1 || version == 2 {
                let _ = read_variable(data, &mut cursor, index_size)?;
            }
            let extent_offset = read_variable(data, &mut cursor, offset_size)?;
            let extent_length = read_variable(data, &mut cursor, length_size)?;
            let Some(_item) = items.iter().find(|item| item.id == item_id) else {
                continue;
            };
            let origin = match construction_method {
                0 => Some(0),
                1 => idat_start,
                _ => None,
            };
            let Some(origin) = origin else { continue };
            let position = origin
                .checked_add(base_offset as usize)
                .and_then(|value| value.checked_add(extent_offset as usize));
            let Some(position) = position else { continue };
            let Some(length) = usize::try_from(extent_length).ok() else {
                continue;
            };
            if length > 0
                && position
                    .checked_add(length)
                    .is_some_and(|end| end <= data.len())
            {
                extents.push(Extent {
                    start: position,
                    len: length,
                    item_id,
                });
            }
        }
    }
    Ok(extents)
}

fn read_variable(data: &[u8], cursor: &mut usize, width: usize) -> Result<u64, CoreError> {
    if width > 8 {
        return Err(parse_error("Unsupported iloc field width"));
    }
    let end = cursor
        .checked_add(width)
        .ok_or_else(|| parse_error("Invalid iloc offset"))?;
    let bytes = data
        .get(*cursor..end)
        .ok_or_else(|| parse_error("Truncated iloc value"))?;
    let value = bytes
        .iter()
        .fold(0u64, |value, byte| (value << 8) | u64::from(*byte));
    *cursor = end;
    Ok(value)
}

fn metadata_entries(
    data: &[u8],
    meta: &BoxRef,
) -> Result<(Vec<MetadataEntry>, Vec<String>), CoreError> {
    let (items, extents) = parse_items(data, meta)?;
    let mut entries = Vec::new();
    let mut warnings = Vec::new();
    for item in items {
        let item_extents = extents
            .iter()
            .filter(|extent| extent.item_id == item.id)
            .collect::<Vec<_>>();
        if item_extents.is_empty() {
            continue;
        }
        let mut raw = Vec::new();
        for extent in &item_extents {
            raw.extend_from_slice(&data[extent.start..extent.start + extent.len]);
        }
        if raw.iter().all(|byte| *byte == 0) {
            continue;
        }
        if item.xmp {
            entries.push(MetadataEntry::new(
                "XMP:Packet",
                format!("XMP metadata ({} bytes)", raw.len()),
                "XMP",
                RiskLevel::High,
                true,
            ));
            continue;
        }
        let exif_data = exif_payload(&raw);
        match exif::Reader::new().read_raw(exif_data.to_vec()) {
            Ok(exif) => {
                for field in exif.fields() {
                    let tag = field.tag.to_string();
                    entries.push(MetadataEntry::new(
                        format!("EXIF:{tag}"),
                        field.display_value().with_unit(&exif).to_string(),
                        "EXIF",
                        crate::core::model::classify_risk(&tag),
                        true,
                    ));
                }
            }
            Err(error) => {
                warnings.push(format!("Failed to parse HEIF EXIF data: {error}"));
                entries.push(MetadataEntry::new(
                    "EXIF:Raw",
                    format!("[unparseable EXIF, {} bytes]", raw.len()),
                    "EXIF",
                    RiskLevel::High,
                    true,
                ));
            }
        }
    }
    Ok((entries, warnings))
}

fn exif_payload(raw: &[u8]) -> &[u8] {
    if raw.len() < 4 {
        return raw;
    }
    let offset = u32::from_be_bytes(raw[..4].try_into().unwrap()) as usize;
    let start = 4usize.saturating_add(offset);
    raw.get(start..)
        .unwrap_or(raw)
        .strip_prefix(b"Exif\0\0")
        .unwrap_or_else(|| raw.get(start..).unwrap_or(raw))
}

fn item_ids_for_cleaning(items: &[Item], opts: &CleanOptions) -> HashSet<u32> {
    let keep_exif = opts.keep_keys.iter().any(|key| key.starts_with("EXIF:"));
    let strip_xmp = !opts.should_keep("XMP:Packet");
    items
        .iter()
        .filter(|item| (item.item_type == *b"Exif" && !keep_exif) || (item.xmp && strip_xmp))
        .map(|item| item.id)
        .collect()
}

fn rewrite_meta(
    data: &[u8],
    meta: &BoxRef,
    stripped_ids: &HashSet<u32>,
) -> Result<Vec<u8>, CoreError> {
    let meta_children = children(data, meta, 4)?;
    let mut payload = data[meta.start + meta.header..meta.start + meta.header + 4].to_vec();
    for child in meta_children {
        let rewritten = match &child.kind {
            b"iinf" => rewrite_iinf(data, &child, stripped_ids)?,
            b"iloc" => rewrite_iloc(data, &child, stripped_ids)?,
            b"iref" => rewrite_iref(data, &child, stripped_ids)?,
            _ => data[child.start..child.end].to_vec(),
        };
        payload.extend_from_slice(&rewritten);
    }
    let new_size = payload.len() + 8;
    if new_size > meta.end - meta.start {
        return Err(parse_error("Rewritten meta box grew unexpectedly"));
    }
    let difference = meta.end - meta.start - new_size;
    if difference >= 8 {
        let free_payload = vec![0; difference - 8];
        let mut free = Vec::with_capacity(difference);
        push_box(b"free", &free_payload, &mut free)?;
        payload.extend_from_slice(&free);
    } else if difference > 0 {
        // A free box needs eight bytes. For the rare smaller remainder, the
        // following data shifts left; update absolute iloc offsets accordingly.
        payload.clear();
        payload.extend_from_slice(&data[meta.start + meta.header..meta.start + meta.header + 4]);
        for child in children(data, meta, 4)? {
            let mut rewritten = match &child.kind {
                b"iinf" => rewrite_iinf(data, &child, stripped_ids)?,
                b"iloc" => rewrite_iloc(data, &child, stripped_ids)?,
                b"iref" => rewrite_iref(data, &child, stripped_ids)?,
                _ => data[child.start..child.end].to_vec(),
            };
            if &child.kind == b"iloc" {
                adjust_iloc_file_offsets(&mut rewritten, meta.end, difference)?;
            }
            payload.extend_from_slice(&rewritten);
        }
    }
    let mut result = Vec::with_capacity(meta.end - meta.start);
    push_box(b"meta", &payload, &mut result)?;
    Ok(result)
}

fn rewrite_iinf(
    data: &[u8],
    iinf: &BoxRef,
    stripped_ids: &HashSet<u32>,
) -> Result<Vec<u8>, CoreError> {
    let fullbox = iinf.start + iinf.header;
    if iinf.end < fullbox + 6 {
        return Ok(data[iinf.start..iinf.end].to_vec());
    }
    let version = data[fullbox];
    let count_pos = fullbox + 4;
    let (entry_count, mut cursor, count_width) = if version == 0 {
        (
            usize::from(read_u16(data, count_pos).unwrap_or(0)),
            count_pos + 2,
            2,
        )
    } else {
        (
            read_u32(data, count_pos).unwrap_or(0) as usize,
            count_pos + 4,
            4,
        )
    };
    let prefix_end = cursor;
    let mut entries = Vec::new();
    for _ in 0..entry_count {
        if cursor >= iinf.end {
            break;
        }
        let Some(entry) = boxes(data, cursor, iinf.end)?.first().cloned() else {
            break;
        };
        let id = if &entry.kind == b"infe" {
            parse_infe(data, &entry).map(|item| item.id)
        } else {
            None
        };
        if !id.is_some_and(|id| stripped_ids.contains(&id)) {
            entries.push(data[entry.start..entry.end].to_vec());
        }
        cursor = entry.end;
    }
    let mut payload = data[fullbox..prefix_end].to_vec();
    let new_count =
        u32::try_from(entries.len()).map_err(|_| parse_error("Too many iinf entries"))?;
    if count_width == 2 {
        let count = u16::try_from(new_count).map_err(|_| parse_error("Too many iinf entries"))?;
        payload[4..6].copy_from_slice(&count.to_be_bytes());
    } else {
        payload[4..8].copy_from_slice(&new_count.to_be_bytes());
    }
    for entry in entries {
        payload.extend_from_slice(&entry);
    }
    let mut output = Vec::new();
    push_box(b"iinf", &payload, &mut output)?;
    Ok(output)
}

fn rewrite_iloc(
    data: &[u8],
    iloc: &BoxRef,
    stripped_ids: &HashSet<u32>,
) -> Result<Vec<u8>, CoreError> {
    let fullbox = iloc.start + iloc.header;
    if iloc.end < fullbox + 6 {
        return Ok(data[iloc.start..iloc.end].to_vec());
    }
    let version = data[fullbox];
    if version > 2 {
        return Ok(data[iloc.start..iloc.end].to_vec());
    }
    let size_fields = data[fullbox + 4];
    let size_fields2 = data[fullbox + 5];
    let offset_size = (size_fields >> 4) as usize;
    let length_size = (size_fields & 0x0f) as usize;
    let base_offset_size = (size_fields2 >> 4) as usize;
    let index_size = if version >= 1 {
        (size_fields2 & 0x0f) as usize
    } else {
        0
    };
    let mut cursor = fullbox + 6;
    let count_pos = cursor;
    let item_count = if version < 2 {
        let count =
            usize::from(read_u16(data, cursor).ok_or_else(|| parse_error("Truncated iloc"))?);
        cursor += 2;
        count
    } else {
        let count = read_u32(data, cursor).ok_or_else(|| parse_error("Truncated iloc"))? as usize;
        cursor += 4;
        count
    };
    let record_start = cursor;
    let mut records = Vec::new();
    for _ in 0..item_count {
        let start = cursor;
        let id = if version < 2 {
            let id = read_u16(data, cursor).ok_or_else(|| parse_error("Truncated iloc item"))?;
            cursor += 2;
            u32::from(id)
        } else {
            let id = read_u32(data, cursor).ok_or_else(|| parse_error("Truncated iloc item"))?;
            cursor += 4;
            id
        };
        if version >= 1 {
            cursor += 2;
        }
        cursor += 2;
        cursor = cursor
            .checked_add(base_offset_size)
            .ok_or_else(|| parse_error("Invalid iloc"))?;
        let extent_count = usize::from(
            read_u16(data, cursor).ok_or_else(|| parse_error("Truncated iloc extents"))?,
        );
        cursor += 2;
        for _ in 0..extent_count {
            if version >= 1 {
                cursor += index_size;
            }
            cursor += offset_size + length_size;
            if cursor > iloc.end {
                return Err(parse_error("Truncated iloc extent"));
            }
        }
        if !stripped_ids.contains(&id) {
            records.push(data[start..cursor].to_vec());
        }
    }
    let mut payload = data[fullbox..count_pos].to_vec();
    if version < 2 {
        let count = u16::try_from(records.len()).map_err(|_| parse_error("Too many iloc items"))?;
        payload.extend_from_slice(&count.to_be_bytes());
    } else {
        let count = u32::try_from(records.len()).map_err(|_| parse_error("Too many iloc items"))?;
        payload.extend_from_slice(&count.to_be_bytes());
    }
    let _ = record_start;
    for record in records {
        payload.extend_from_slice(&record);
    }
    let mut output = Vec::new();
    push_box(b"iloc", &payload, &mut output)?;
    Ok(output)
}

fn adjust_iloc_file_offsets(
    iloc_box: &mut [u8],
    old_meta_end: usize,
    amount: usize,
) -> Result<(), CoreError> {
    let parsed = boxes(iloc_box, 0, iloc_box.len())?;
    let Some(iloc) = parsed.first() else {
        return Ok(());
    };
    let fullbox = iloc.header;
    let version = *iloc_box
        .get(fullbox)
        .ok_or_else(|| parse_error("Truncated iloc"))?;
    if version > 2 {
        return Ok(());
    }
    let offset_size = (iloc_box[fullbox + 4] >> 4) as usize;
    let length_size = (iloc_box[fullbox + 4] & 0x0f) as usize;
    let base_size = (iloc_box[fullbox + 5] >> 4) as usize;
    let index_size = if version >= 1 {
        (iloc_box[fullbox + 5] & 0x0f) as usize
    } else {
        0
    };
    if [offset_size, base_size, length_size, index_size]
        .into_iter()
        .any(|width| width > 8)
    {
        return Err(parse_error("Unsupported iloc field width"));
    }
    let mut cursor = fullbox + 6;
    let count = if version < 2 {
        let n = read_u16(iloc_box, cursor).ok_or_else(|| parse_error("Truncated iloc"))? as usize;
        cursor += 2;
        n
    } else {
        let n = read_u32(iloc_box, cursor).ok_or_else(|| parse_error("Truncated iloc"))? as usize;
        cursor += 4;
        n
    };
    for _ in 0..count {
        cursor += if version < 2 { 2 } else { 4 };
        let method = if version >= 1 {
            let method =
                read_u16(iloc_box, cursor).ok_or_else(|| parse_error("Truncated iloc"))? & 0x0f;
            cursor += 2;
            method
        } else {
            0
        };
        cursor += 2;
        let base_pos = cursor;
        let base = read_variable(iloc_box, &mut cursor, base_size)?;
        let extent_count =
            read_u16(iloc_box, cursor).ok_or_else(|| parse_error("Truncated iloc"))? as usize;
        cursor += 2;
        for _ in 0..extent_count {
            if version >= 1 {
                cursor += index_size;
            }
            let offset_pos = cursor;
            let offset = read_variable(iloc_box, &mut cursor, offset_size)?;
            let length = read_variable(iloc_box, &mut cursor, length_size)?;
            if method == 0 && base.saturating_add(offset) >= old_meta_end as u64 {
                let adjusted = base.saturating_add(offset).saturating_sub(amount as u64);
                let new_base = if base >= old_meta_end as u64 {
                    base.saturating_sub(amount as u64)
                } else {
                    base
                };
                let new_offset = adjusted.saturating_sub(new_base);
                write_variable(iloc_box, base_pos, base_size, new_base)?;
                write_variable(iloc_box, offset_pos, offset_size, new_offset)?;
            }
            let _ = length;
        }
    }
    Ok(())
}

fn write_variable(data: &mut [u8], pos: usize, width: usize, value: u64) -> Result<(), CoreError> {
    if width > 8 || (width < 8 && value >= (1u64 << (width * 8))) {
        return Err(parse_error("Adjusted iloc offset does not fit its field"));
    }
    let end = pos
        .checked_add(width)
        .ok_or_else(|| parse_error("Invalid iloc offset"))?;
    let target = data
        .get_mut(pos..end)
        .ok_or_else(|| parse_error("Truncated iloc value"))?;
    for (index, byte) in target.iter_mut().enumerate() {
        let shift = (width - index - 1) * 8;
        *byte = (value >> shift) as u8;
    }
    Ok(())
}

fn rewrite_iref(
    data: &[u8],
    iref: &BoxRef,
    stripped_ids: &HashSet<u32>,
) -> Result<Vec<u8>, CoreError> {
    let fullbox = iref.start + iref.header;
    if iref.end < fullbox + 4 {
        return Ok(data[iref.start..iref.end].to_vec());
    }
    let version = data[fullbox];
    let id_width = if version == 0 { 2 } else { 4 };
    let mut payload = data[fullbox..fullbox + 4].to_vec();
    for reference in boxes(data, fullbox + 4, iref.end)? {
        let body = reference.start + reference.header;
        if body + id_width + 2 > reference.end {
            continue;
        }
        let from_id = read_item_id(data, body, id_width).unwrap();
        let count_pos = body + id_width;
        let to_count = usize::from(read_u16(data, count_pos).unwrap());
        let ids_pos = count_pos + 2;
        if ids_pos + to_count * id_width > reference.end {
            return Err(parse_error("Truncated iref child box"));
        }
        let mut to_ids = Vec::new();
        for index in 0..to_count {
            let pos = ids_pos + index * id_width;
            let to_id = read_item_id(data, pos, id_width).unwrap();
            if !stripped_ids.contains(&to_id) {
                to_ids.push(to_id);
            }
        }
        if stripped_ids.contains(&from_id) {
            continue;
        }
        if to_ids.is_empty() {
            continue;
        }
        let mut child_payload = Vec::new();
        child_payload.extend_from_slice(&data[body..body + id_width]);
        child_payload.extend_from_slice(&(to_ids.len() as u16).to_be_bytes());
        for id in to_ids {
            if id_width == 2 {
                child_payload.extend_from_slice(&(id as u16).to_be_bytes());
            } else {
                child_payload.extend_from_slice(&id.to_be_bytes());
            }
        }
        push_box(&reference.kind, &child_payload, &mut payload)?;
    }
    if payload.len() == 4 {
        return Ok(Vec::new());
    }
    let mut output = Vec::new();
    push_box(b"iref", &payload, &mut output)?;
    Ok(output)
}

fn read_item_id(data: &[u8], pos: usize, width: usize) -> Option<u32> {
    match width {
        2 => read_u16(data, pos).map(u32::from),
        4 => read_u32(data, pos),
        _ => None,
    }
}

impl MetadataHandler for HeifHandler {
    fn detect(&self, _path: &Path, header: &[u8]) -> Option<FormatKind> {
        if header.len() < 12 || &header[4..8] != b"ftyp" {
            return None;
        }
        let box_size = read_u32(header, 0)? as usize;
        if box_size != 0 && box_size < 12 {
            return None;
        }
        let end = if box_size == 0 {
            header.len()
        } else {
            box_size.min(header.len())
        };
        if end < 12 {
            return None;
        }
        let mut brands = Vec::new();
        brands.push(&header[8..12]);
        if end >= 16 {
            for brand in header[16..end].as_chunks::<4>().0 {
                brands.push(brand);
            }
        }
        if brands
            .iter()
            .any(|brand| matches!(*brand, b"avif" | b"avis"))
        {
            return Some(FormatKind::Avif);
        }
        brands
            .iter()
            .any(|brand| {
                matches!(
                    *brand,
                    b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"mif1" | b"msf1"
                )
            })
            .then_some(FormatKind::Heic)
    }

    fn inspect(
        &self,
        path: &Path,
        _format: FormatKind,
    ) -> Result<(Vec<MetadataEntry>, Vec<String>), CoreError> {
        let data = fs::read(path)?;
        let top_level = boxes(&data, 0, data.len())?;
        let meta = top_level
            .iter()
            .find(|box_ref| &box_ref.kind == b"meta")
            .ok_or_else(|| parse_error("HEIF meta box not found"))?;
        metadata_entries(&data, meta)
    }

    fn clean(
        &self,
        input: &Path,
        output: &Path,
        format: FormatKind,
        opts: &CleanOptions,
    ) -> Result<CleanReport, CoreError> {
        let (before, warnings) = self.inspect(input, format)?;
        if opts.dry_run {
            let removed_count = before
                .iter()
                .filter(|entry| opts.will_remove_entry(entry))
                .count();
            let remaining_entries = before
                .into_iter()
                .filter(|entry| !opts.will_remove_entry(entry))
                .map(|mut entry| {
                    entry.will_remove = false;
                    entry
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

        let mut data = fs::read(input)?;
        let top_level = boxes(&data, 0, data.len())?;
        let meta = top_level
            .iter()
            .find(|box_ref| &box_ref.kind == b"meta")
            .ok_or_else(|| parse_error("HEIF meta box not found"))?;
        let (items, extents) = parse_items(&data, meta)?;
        let stripped_ids = item_ids_for_cleaning(&items, opts);
        if stripped_ids.is_empty() {
            write_atomic(output, &data, Some(input))?;
            let (remaining_entries, after_warnings) = self.inspect(output, format)?;
            let mut all_warnings = warnings;
            all_warnings.extend(after_warnings);
            return Ok(CleanReport {
                input_path: input.to_path_buf(),
                output_path: output.to_path_buf(),
                format,
                removed_count: 0,
                remaining_entries,
                warnings: all_warnings,
                dry_run: false,
            });
        }

        for extent in extents {
            if stripped_ids.contains(&extent.item_id) {
                data[extent.start..extent.start + extent.len].fill(0);
            }
        }
        let rewritten_meta = rewrite_meta(&data, meta, &stripped_ids)?;
        data.splice(meta.start..meta.end, rewritten_meta);
        write_atomic(output, &data, Some(input))?;
        let (remaining_entries, after_warnings) = self.inspect(output, format)?;
        let mut all_warnings = warnings;
        all_warnings.extend(after_warnings);
        let removed_count = before.len().saturating_sub(remaining_entries.len());
        Ok(CleanReport {
            input_path: input.to_path_buf(),
            output_path: output.to_path_buf(),
            format,
            removed_count,
            remaining_entries,
            warnings: all_warnings,
            dry_run: false,
        })
    }
}
