use crate::core::handler::MetadataHandler;
use crate::core::model::{
    classify_risk, CleanOptions, CleanReport, CoreError, FormatKind, MetadataEntry, RiskLevel,
};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use tempfile::NamedTempFile;

const XMP_UUID: [u8; 16] = [
    0xbe, 0x7a, 0xcf, 0xcb, 0x97, 0xa9, 0x42, 0xe8, 0x9c, 0x71, 0x99, 0x94, 0x91, 0xe3, 0xaf, 0xac,
];

pub struct VideoHandler;

#[derive(Clone, Copy)]
struct BoxRef {
    start: usize,
    size: usize,
    head: usize,
    kind: [u8; 4],
}

fn box_at(data: &[u8], pos: usize, end: usize) -> Result<Option<BoxRef>, CoreError> {
    if pos == end {
        return Ok(None);
    }
    if pos > end || end - pos < 8 {
        return Err(CoreError::ParseError("Truncated ISOBMFF box header".into()));
    }
    let size32 = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as u64;
    let kind: [u8; 4] = data[pos + 4..pos + 8].try_into().unwrap();
    let (size, head) = if size32 == 1 {
        if end - pos < 16 {
            return Err(CoreError::ParseError("Truncated largesize box".into()));
        }
        (
            u64::from_be_bytes(data[pos + 8..pos + 16].try_into().unwrap()),
            16usize,
        )
    } else if size32 == 0 {
        ((end - pos) as u64, 8usize)
    } else {
        (size32, 8usize)
    };
    if size < head as u64 || size > (end - pos) as u64 || size > usize::MAX as u64 {
        return Err(CoreError::ParseError(format!(
            "Invalid ISOBMFF box size for {:?}",
            String::from_utf8_lossy(&kind)
        )));
    }
    Ok(Some(BoxRef {
        start: pos,
        size: size as usize,
        head,
        kind,
    }))
}

fn boxes(data: &[u8], start: usize, end: usize) -> Result<Vec<BoxRef>, CoreError> {
    let mut out = Vec::new();
    let mut p = start;
    while p < end {
        let b = box_at(data, p, end)?.ok_or_else(|| CoreError::ParseError("Missing box".into()))?;
        p += b.size;
        out.push(b);
    }
    Ok(out)
}
fn name(k: &[u8; 4]) -> String {
    String::from_utf8_lossy(k).into_owned()
}
fn item_value(data: &[u8], b: BoxRef) -> String {
    let body = &data[b.start + b.head..b.start + b.size];
    if body.len() > 8 && body[4..8] == *b"data" && body.len() > 16 {
        String::from_utf8_lossy(&body[16..])
            .trim_matches('\0')
            .to_string()
    } else {
        format!("{} bytes", body.len())
    }
}
fn metadata_entries(
    data: &[u8],
    b: BoxRef,
    entries: &mut Vec<MetadataEntry>,
    under_udta: bool,
) -> Result<(), CoreError> {
    let mut content = b.start + b.head;
    let end = b.start + b.size;
    if b.kind == *b"meta" && end.saturating_sub(content) >= 4 {
        content += 4;
    }
    for child in boxes(data, content, end)? {
        let n = name(&child.kind);
        if b.kind == *b"udta" {
            if child.kind == *b"meta" {
                metadata_entries(data, child, entries, false)?;
                continue;
            }
            let quicktime_atom = child.kind[0] == 0xa9;
            let recognized = quicktime_atom
                || matches!(
                    &child.kind,
                    b"name"
                        | b"auth"
                        | b"titl"
                        | b"dscp"
                        | b"cprt"
                        | b"albm"
                        | b"yrrc"
                        | b"gnre"
                        | b"perf"
                        | b"psdp"
                        | b"kywd"
                        | b"loci"
                        | b"rtng"
                );
            if recognized {
                let key = if child.kind == *b"\xa9xyz" {
                    "MP4:GPS:xyz".to_string()
                } else {
                    format!("MP4:udta:{n}")
                };
                entries.push(MetadataEntry::new(
                    key.clone(),
                    item_value(data, child),
                    "Video metadata",
                    if key.ends_with(":xyz") {
                        RiskLevel::High
                    } else {
                        classify_risk(&key)
                    },
                    true,
                ));
            } else if !entries.iter().any(|entry| entry.key == "MP4:udta") {
                entries.push(MetadataEntry::new(
                    "MP4:udta",
                    format!("Unrecognized atom {n}"),
                    "Video metadata",
                    RiskLevel::Medium,
                    true,
                ));
            }
        } else if b.kind == *b"meta" {
            if child.kind == *b"ilst" {
                let ilst_start = child.start + child.head;
                for item in boxes(data, ilst_start, child.start + child.size)? {
                    let item_name = name(&item.kind);
                    let key = if item.kind == *b"\xa9xyz" {
                        "MP4:GPS:xyz".to_string()
                    } else {
                        format!("MP4:meta:{item_name}")
                    };
                    entries.push(MetadataEntry::new(
                        key.clone(),
                        item_value(data, item),
                        "Video metadata",
                        if key.ends_with(":xyz") {
                            RiskLevel::High
                        } else {
                            classify_risk(&key)
                        },
                        true,
                    ));
                }
            } else if child.kind == *b"keys" {
                entries.push(MetadataEntry::new(
                    "MP4:meta:keys",
                    item_value(data, child),
                    "Video metadata",
                    RiskLevel::Medium,
                    true,
                ));
            }
        } else if child.kind == *b"udta" || child.kind == *b"meta" {
            metadata_entries(data, child, entries, child.kind == *b"udta")?;
        }
    }
    if b.kind == *b"meta" && !entries.iter().any(|e| e.key.starts_with("MP4:meta:")) {
        entries.push(MetadataEntry::new(
            "MP4:meta",
            "Metadata atom",
            "Video metadata",
            RiskLevel::Medium,
            true,
        ));
    }
    let _ = under_udta;
    Ok(())
}

fn walk_moov(data: &[u8], entries: &mut Vec<MetadataEntry>) -> Result<(), CoreError> {
    let top = boxes(data, 0, data.len())?;
    for b in top {
        if b.kind == *b"moov" {
            walk_container(data, b, entries)?;
        }
    }
    Ok(())
}
fn walk_container(
    data: &[u8],
    b: BoxRef,
    entries: &mut Vec<MetadataEntry>,
) -> Result<(), CoreError> {
    let mut p = b.start + b.head;
    let end = b.start + b.size;
    if b.kind == *b"meta" {
        p += 4;
    }
    for c in boxes(data, p, end)? {
        if c.kind == *b"udta" || c.kind == *b"meta" {
            metadata_entries(data, c, entries, c.kind == *b"udta")?;
        }
        if matches!(&c.kind, b"trak" | b"moov" | b"mdia") {
            walk_container(data, c, entries)?;
        }
        if matches!(&c.kind, b"mvhd" | b"tkhd" | b"mdhd") {
            let body = &data[c.start + c.head..c.start + c.size];
            if !body.is_empty() {
                let version = body[0];
                let (co, mo) = if version == 1 {
                    (4usize, 12usize)
                } else {
                    (4usize, 8usize)
                };
                for (label, off) in [("creation_time", co), ("modification_time", mo)] {
                    if body.len() >= off + if version == 1 { 8 } else { 4 } {
                        let t = if version == 1 {
                            u64::from_be_bytes(body[off..off + 8].try_into().unwrap())
                        } else {
                            u32::from_be_bytes(body[off..off + 4].try_into().unwrap()) as u64
                        };
                        if t > 0 {
                            let key = format!("MP4:{}:{label}", name(&c.kind));
                            entries.push(MetadataEntry::new(
                                key.clone(),
                                t.to_string(),
                                "Video timestamps",
                                RiskLevel::Medium,
                                true,
                            ));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn read_box(
    file: &mut File,
    start: u64,
    file_len: u64,
) -> Result<(Vec<u8>, [u8; 4], u64), CoreError> {
    file.seek(SeekFrom::Start(start))?;
    let mut h = [0u8; 16];
    file.read_exact(&mut h[..8])?;
    let s32 = u32::from_be_bytes(h[..4].try_into().unwrap()) as u64;
    let kind = h[4..8].try_into().unwrap();
    let (size, hs) = if s32 == 1 {
        file.read_exact(&mut h[8..16])?;
        (u64::from_be_bytes(h[8..16].try_into().unwrap()), 16usize)
    } else if s32 == 0 {
        (file_len - start, 8usize)
    } else {
        (s32, 8usize)
    };
    if size < hs as u64
        || start.checked_add(size).filter(|x| *x <= file_len).is_none()
        || size > usize::MAX as u64
    {
        return Err(CoreError::ParseError(
            "Invalid top-level ISOBMFF box".into(),
        ));
    }
    let mut v = vec![0u8; size as usize];
    v[..hs].copy_from_slice(&h[..hs]);
    file.read_exact(&mut v[hs..])?;
    Ok((v, kind, size))
}
fn has_xmp_uuid_prefix(raw: &[u8]) -> bool {
    let start = if raw.len() >= 16 && raw[..4] == 1u32.to_be_bytes() {
        16
    } else {
        8
    };
    raw.len() >= start + 16 && raw[start..start + 16] == XMP_UUID
}
fn append_box(out: &mut Vec<u8>, kind: [u8; 4], body: &[u8], largesize: bool) {
    let s8 = body.len().saturating_add(8);
    if largesize || s8 > u32::MAX as usize {
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(&kind);
        out.extend_from_slice(&((body.len() as u64) + 16).to_be_bytes());
    } else {
        out.extend_from_slice(&(s8 as u32).to_be_bytes());
        out.extend_from_slice(&kind);
    }
    out.extend_from_slice(body);
}
fn clean_children(
    data: &[u8],
    start: usize,
    end: usize,
    opts: &CleanOptions,
    parent: &[u8; 4],
    delta: i64,
) -> Result<Vec<u8>, CoreError> {
    let mut out = Vec::new();
    let mut p = start;
    while p < end {
        let b = box_at(data, p, end)?
            .ok_or_else(|| CoreError::ParseError("Missing child box".into()))?;
        let raw = &data[b.start..b.start + b.size];
        let nm = name(&b.kind);
        let mdkey = if b.kind == *b"meta" {
            "MP4:meta".to_string()
        } else {
            String::new()
        };
        if b.kind == *b"udta" {
            let mut childout = Vec::new();
            let mut cp = b.start + b.head;
            while cp < b.start + b.size {
                let c = box_at(data, cp, b.start + b.size)?.unwrap();
                let cn = name(&c.kind);
                let quicktime_atom = c.kind[0] == 0xa9;
                let recognized = quicktime_atom
                    || matches!(
                        &c.kind,
                        b"name"
                            | b"auth"
                            | b"titl"
                            | b"dscp"
                            | b"cprt"
                            | b"albm"
                            | b"yrrc"
                            | b"gnre"
                            | b"perf"
                            | b"psdp"
                            | b"kywd"
                            | b"loci"
                            | b"rtng"
                    );
                let key = if c.kind == *b"\xa9xyz" {
                    "MP4:GPS:xyz".into()
                } else if c.kind == *b"meta" {
                    "MP4:meta".into()
                } else if recognized {
                    format!("MP4:udta:{cn}")
                } else {
                    "MP4:udta".into()
                };
                if opts.should_keep(&key) {
                    childout.extend_from_slice(&data[c.start..c.start + c.size]);
                } else if c.kind == *b"meta" {
                    let cleaned = clean_children(
                        data,
                        c.start + c.head + 4,
                        c.start + c.size,
                        opts,
                        b"meta",
                        delta,
                    )?;
                    if !cleaned.is_empty() {
                        let mut body = vec![0; 4];
                        body.extend(cleaned);
                        append_box(&mut childout, c.kind, &body, c.head == 16);
                    }
                }
                cp += c.size;
            }
            if !childout.is_empty() {
                let mut wrapped = Vec::new();
                append_box(&mut wrapped, b.kind, &childout, b.head == 16);
                out.extend(wrapped);
            }
        } else if b.kind == *b"ilst" {
            let mut kept = Vec::new();
            let mut ip = b.start + b.head;
            while ip < b.start + b.size {
                let item = box_at(data, ip, b.start + b.size)?
                    .ok_or_else(|| CoreError::ParseError("Missing ilst item".into()))?;
                let item_name = name(&item.kind);
                let key = if item.kind == *b"\xa9xyz" {
                    "MP4:GPS:xyz".to_string()
                } else {
                    format!("MP4:meta:{item_name}")
                };
                if opts.should_keep(&key) {
                    kept.extend_from_slice(&data[item.start..item.start + item.size]);
                }
                ip += item.size;
            }
            if !kept.is_empty() {
                append_box(&mut out, b.kind, &kept, b.head == 16);
            }
        } else if b.kind == *b"keys" {
            if opts.should_keep("MP4:meta:keys") {
                out.extend_from_slice(raw);
            }
        } else if b.kind == *b"meta" {
            if opts.should_keep(&mdkey) {
                out.extend_from_slice(raw);
            } else {
                let cleaned = clean_children(
                    data,
                    b.start + b.head + 4,
                    b.start + b.size,
                    opts,
                    b"meta",
                    delta,
                )?;
                if !cleaned.is_empty() {
                    let mut body = data[b.start + b.head..b.start + b.head + 4].to_vec();
                    body.extend(cleaned);
                    append_box(&mut out, b.kind, &body, b.head == 16);
                }
            }
        } else if matches!(&b.kind, b"mvhd" | b"tkhd" | b"mdhd") {
            let label = name(&b.kind);
            let mut body = data[b.start + b.head..b.start + b.size].to_vec();
            let v = body.first().copied().unwrap_or(0);
            let (co, mo, n) = if v == 1 { (4, 12, 8) } else { (4, 8, 4) };
            for (field, off) in [("creation_time", co), ("modification_time", mo)] {
                if !opts.should_keep(&format!("MP4:{label}:{field}")) && body.len() >= off + n {
                    body[off..off + n].fill(0);
                }
            }
            append_box(&mut out, b.kind, &body, b.head == 16);
        } else if matches!(&b.kind, b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl") {
            let body = clean_children(
                data,
                b.start + b.head,
                b.start + b.size,
                opts,
                &b.kind,
                delta,
            )?;
            append_box(&mut out, b.kind, &body, b.head == 16);
        } else if b.kind == *b"stco" || b.kind == *b"co64" {
            let mut body = data[b.start + b.head..b.start + b.size].to_vec();
            if body.len() >= 8 {
                let count = u32::from_be_bytes(body[4..8].try_into().unwrap()) as usize;
                let width = if b.kind == *b"stco" { 4 } else { 8 };
                if count > (body.len() - 8) / width {
                    return Err(CoreError::ParseError("Truncated chunk offset table".into()));
                }
                for i in 0..count {
                    let o = 8 + i * width;
                    if width == 4 {
                        let x = u32::from_be_bytes(body[o..o + 4].try_into().unwrap()) as i128;
                        let y = x + delta as i128;
                        if !(0..=u32::MAX as i128).contains(&y) {
                            return Err(CoreError::CleanError(
                                "32-bit chunk offset overflow after moov relocation".into(),
                            ));
                        }
                        body[o..o + 4].copy_from_slice(&(y as u32).to_be_bytes());
                    } else {
                        let x = u64::from_be_bytes(body[o..o + 8].try_into().unwrap()) as i128;
                        let y = x + delta as i128;
                        if !(0..=u64::MAX as i128).contains(&y) {
                            return Err(CoreError::CleanError(
                                "64-bit chunk offset overflow after moov relocation".into(),
                            ));
                        }
                        body[o..o + 8].copy_from_slice(&(y as u64).to_be_bytes());
                    }
                }
            }
            append_box(&mut out, b.kind, &body, b.head == 16);
        } else {
            out.extend_from_slice(raw);
        }
        let _ = parent;
        let _ = &nm;
        p += b.size;
    }
    Ok(out)
}
impl MetadataHandler for VideoHandler {
    fn detect(&self, path: &Path, header: &[u8]) -> Option<FormatKind> {
        if header.len() < 12 || &header[4..8] != b"ftyp" {
            return None;
        }
        let brand = &header[8..12];
        let ext = path
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let generic = matches!(
            brand,
            b"isom" | b"iso2" | b"iso3" | b"iso4" | b"iso5" | b"iso6"
        );
        if generic && matches!(ext.as_str(), "mp4" | "mov" | "m4v") && header.len() >= 16 {
            let end =
                (u32::from_be_bytes(header[..4].try_into().unwrap()) as usize).min(header.len());
            let mut i = 16;
            while i + 4 <= end {
                let compatible = &header[i..i + 4];
                if compatible == b"qt  " && ext == "mov" {
                    return Some(FormatKind::Mov);
                }
                if matches!(compatible, b"M4V " | b"M4VH" | b"M4VP") {
                    return Some(FormatKind::M4v);
                }
                i += 4;
            }
            return Some(match ext.as_str() {
                "mov" => FormatKind::Mov,
                "m4v" => FormatKind::M4v,
                _ => FormatKind::Mp4,
            });
        }
        if brand == b"qt  " {
            return Some(FormatKind::Mov);
        }
        if matches!(brand, b"M4V " | b"M4VH" | b"M4VP") {
            return Some(FormatKind::M4v);
        }
        if matches!(
            brand,
            b"isom"
                | b"iso2"
                | b"iso3"
                | b"iso4"
                | b"iso5"
                | b"iso6"
                | b"mp41"
                | b"mp42"
                | b"avc1"
                | b"dash"
                | b"mp71"
                | b"MSNV"
                | b"NDAS"
                | b"NDSC"
                | b"NDSH"
                | b"NDSM"
                | b"NDSP"
                | b"NDSS"
                | b"NDXC"
                | b"NDXH"
                | b"NDXM"
                | b"NDXP"
                | b"NDXS"
        ) {
            return Some(FormatKind::Mp4);
        }
        None
    }
    fn inspect(
        &self,
        path: &Path,
        _format: FormatKind,
    ) -> Result<(Vec<MetadataEntry>, Vec<String>), CoreError> {
        let mut f = File::open(path)?;
        let len = f.metadata()?.len();
        let mut p = 0;
        let mut entries = Vec::new();
        let mut warnings = Vec::new();
        while p < len {
            f.seek(SeekFrom::Start(p))?;
            let mut h = [0; 16];
            f.read_exact(&mut h[..8])?;
            let sz = u32::from_be_bytes(h[..4].try_into().unwrap()) as u64;
            let kind: [u8; 4] = h[4..8].try_into().unwrap();
            let (size, head) = if sz == 1 {
                f.read_exact(&mut h[8..16])?;
                (u64::from_be_bytes(h[8..16].try_into().unwrap()), 16)
            } else if sz == 0 {
                (len - p, 8)
            } else {
                (sz, 8)
            };
            if size < head || p + size > len {
                return Err(CoreError::ParseError("Invalid top-level box size".into()));
            }
            if kind == *b"moov" {
                let (buf, _, _) = read_box(&mut f, p, len)?;
                walk_moov(&buf, &mut entries)?;
            } else if kind == *b"uuid" && size >= head + 16 {
                let mut id = [0; 16];
                f.read_exact(&mut id)?;
                if id == XMP_UUID {
                    entries.push(MetadataEntry::new(
                        "MP4:XMP",
                        "Embedded XMP packet",
                        "XMP",
                        RiskLevel::High,
                        true,
                    ));
                }
            } else if kind == *b"meta" {
                let (buf, _, _) = read_box(&mut f, p, len)?;
                if let Some(b) = box_at(&buf, 0, buf.len())? {
                    metadata_entries(&buf, b, &mut entries, false)?;
                }
            }
            p += size;
        }
        if entries.is_empty() {
            warnings.push("No supported video metadata atoms found.".into());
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
        let (before, warnings) = self.inspect(input, format)?;
        if opts.dry_run {
            let remaining = before
                .iter()
                .filter(|e| !opts.will_remove_entry(e))
                .cloned()
                .collect();
            let removed = before.iter().filter(|e| opts.will_remove_entry(e)).count();
            return Ok(CleanReport {
                input_path: input.into(),
                output_path: output.into(),
                format,
                removed_count: removed,
                remaining_entries: remaining,
                warnings,
                dry_run: true,
            });
        }
        let parent = output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let mut src = File::open(input)?;
        let len = src.metadata()?.len();
        let mut boxes_raw = Vec::<(u64, u64, [u8; 4], Option<Vec<u8>>)>::new();
        let mut p = 0;
        while p < len {
            src.seek(SeekFrom::Start(p))?;
            let mut h = [0; 16];
            src.read_exact(&mut h[..8])?;
            let s = u32::from_be_bytes(h[..4].try_into().unwrap()) as u64;
            let k: [u8; 4] = h[4..8].try_into().unwrap();
            let (sz, hs) = if s == 1 {
                src.read_exact(&mut h[8..16])?;
                (u64::from_be_bytes(h[8..16].try_into().unwrap()), 16)
            } else if s == 0 {
                (len - p, 8)
            } else {
                (s, 8)
            };
            if sz < hs || p + sz > len {
                return Err(CoreError::ParseError("Invalid top-level box size".into()));
            }
            let data = if k == *b"moov" {
                Some(read_box(&mut src, p, len)?.0)
            } else if k == *b"uuid" && sz >= hs + 16 {
                src.seek(SeekFrom::Start(p))?;
                let prefix_len = (hs + 16) as usize;
                let mut prefix = vec![0; prefix_len];
                src.read_exact(&mut prefix)?;
                Some(prefix)
            } else {
                None
            };
            boxes_raw.push((p, sz, k, data));
            p += sz;
        }
        // Calculate the relocated mdat position after all filtered boxes before it.
        let mut mdat_delta = 0i64;
        let mut mdat_seen = false;
        for (_, sz, k, data) in &boxes_raw {
            if *k == *b"mdat" {
                mdat_seen = true;
                break;
            }
            let mut new = *sz;
            if let Some(raw) = data {
                if *k == *b"moov" {
                    let b = box_at(raw, 0, raw.len())?.unwrap();
                    let body =
                        clean_children(raw, b.start + b.head, b.start + b.size, opts, b"moov", 0)?;
                    let compact_size = body.len() as u64 + 8;
                    new = body.len() as u64
                        + if b.head == 16 || compact_size > u32::MAX as u64 {
                            16
                        } else {
                            8
                        };
                } else if (*k == *b"meta" && !opts.should_keep("MP4:meta"))
                    || (*k == *b"uuid" && has_xmp_uuid_prefix(raw) && !opts.should_keep("MP4:XMP"))
                {
                    new = 0;
                }
            }
            mdat_delta +=
                (new as i128 - *sz as i128).clamp(i64::MIN as i128, i64::MAX as i128) as i64;
        }
        if !mdat_seen {
            mdat_delta = 0;
        }
        let mut tmp = NamedTempFile::new_in(parent)?;
        for (top_pos, sz, k, data) in &boxes_raw {
            if *k == *b"meta" && !opts.should_keep("MP4:meta") {
                continue;
            }
            if *k == *b"uuid" {
                if let Some(raw) = data {
                    if has_xmp_uuid_prefix(raw) && !opts.should_keep("MP4:XMP") {
                        continue;
                    }
                }
            }
            if *k == *b"moov" {
                let raw = data
                    .as_ref()
                    .ok_or_else(|| CoreError::CleanError("Missing moov data".into()))?;
                let b = box_at(raw, 0, raw.len())?.unwrap();
                let body = clean_children(
                    raw,
                    b.start + b.head,
                    b.start + b.size,
                    opts,
                    b"moov",
                    mdat_delta,
                )?;
                let mut rewritten = Vec::new();
                append_box(&mut rewritten, *k, &body, b.head == 16);
                tmp.write_all(&rewritten)?;
            } else {
                src.seek(SeekFrom::Start(*top_pos))?;
                let mut remain = *sz;
                let mut buf = [0u8; 64 * 1024];
                while remain > 0 {
                    let n = (remain as usize).min(buf.len());
                    src.read_exact(&mut buf[..n])?;
                    tmp.write_all(&buf[..n])?;
                    remain -= n as u64;
                }
            }
        }
        tmp.as_file().sync_all()?;
        verify_top(tmp.as_file_mut())?;
        if let Ok(meta) = fs::metadata(input) {
            let _ = fs::set_permissions(tmp.path(), meta.permissions());
        }
        tmp.persist(output).map_err(|e| CoreError::Io(e.error))?;
        let (remaining_entries, _) = self.inspect(output, format)?;
        let removed_count = before.len().saturating_sub(remaining_entries.len());
        Ok(CleanReport {
            input_path: input.into(),
            output_path: output.into(),
            format,
            removed_count,
            remaining_entries,
            warnings,
            dry_run: false,
        })
    }
}
fn verify_top(file: &mut File) -> Result<(), CoreError> {
    file.seek(SeekFrom::Start(0))?;
    let len = file.metadata()?.len();
    let mut p = 0;
    while p < len {
        file.seek(SeekFrom::Start(p))?;
        let mut h = [0; 16];
        file.read_exact(&mut h[..8])?;
        let n = u32::from_be_bytes(h[..4].try_into().unwrap()) as u64;
        let size = if n == 1 {
            file.read_exact(&mut h[8..16])?;
            u64::from_be_bytes(h[8..16].try_into().unwrap())
        } else if n == 0 {
            len - p
        } else {
            n
        };
        if size < 8 || p + size > len {
            return Err(CoreError::CleanError(
                "Output top-level box verification failed".into(),
            ));
        }
        p += size;
    }
    Ok(())
}
