use assert_cmd::Command;
use img_parts::jpeg::{markers, Jpeg, JpegSegment};
use img_parts::png::{Png, PngChunk};
use img_parts::{Bytes, ImageEXIF};
use lopdf::{dictionary, Document, Object, Stream};
use metastrip::core::handler::HandlerRegistry;
use metastrip::core::model::{CleanMode, CleanOptions, FormatKind, RiskLevel};
use metastrip::core::scanner::{clean_file, inspect_file};
use serde_json::Value;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

fn clean_opts(dir: &Path, keep: &[&str]) -> CleanOptions {
    CleanOptions {
        mode: CleanMode::SafeCopy,
        output_dir: Some(dir.to_path_buf()),
        keep_orientation: false,
        dry_run: false,
        keep_keys: keep.iter().map(|key| (*key).to_string()).collect(),
    }
}

fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&((payload.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn append_box(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&mp4_box(kind, payload));
}

fn full_box(kind: &[u8; 4], version_flags: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut body = version_flags.to_vec();
    body.extend_from_slice(payload);
    mp4_box(kind, &body)
}

fn heif_fixture(brand: &[u8; 4]) -> Vec<u8> {
    let image = b"IMAGE_PAYLOAD_1234";
    let exif = [0u8, 0, 0, 0]
        .into_iter()
        .chain(build_make_and_orientation_exif("SecretCam", 6))
        .collect::<Vec<_>>();
    let xmp = b"<x:xmpmeta>SENSITIVE_XMP_PACKET</x:xmpmeta>";
    let ftyp = {
        let mut p = brand.to_vec();
        p.extend_from_slice(&0u32.to_be_bytes());
        p.extend_from_slice(brand);
        mp4_box(b"ftyp", &p)
    };
    let mut hdlr_body = vec![0; 8];
    hdlr_body.extend_from_slice(b"pict");
    hdlr_body.extend_from_slice(&[0; 12]);
    hdlr_body.push(0);
    let hdlr = full_box(b"hdlr", [0; 4], &hdlr_body);

    let mut iinf_body = vec![0, 0, 0, 0];
    iinf_body.extend_from_slice(&3u16.to_be_bytes());
    for (id, typ, extra) in [
        (1u16, b"av01" as &[u8; 4], b"image\0".as_slice()),
        (2, b"Exif", b"exif\0"),
        (3, b"mime", b"xmp\0application/rdf+xml\0"),
    ] {
        let mut payload = vec![2, 0, 0, 0];
        payload.extend_from_slice(&id.to_be_bytes());
        payload.extend_from_slice(&0u16.to_be_bytes());
        payload.extend_from_slice(typ);
        payload.extend_from_slice(extra);
        append_box(&mut iinf_body, b"infe", &payload);
    }
    let iinf = mp4_box(b"iinf", &iinf_body);
    let mut iref_body = vec![0; 4];
    for from in [2u16, 3] {
        let mut ref_body = from.to_be_bytes().to_vec();
        ref_body.extend_from_slice(&1u16.to_be_bytes());
        ref_body.extend_from_slice(&1u16.to_be_bytes());
        append_box(&mut iref_body, b"cdsc", &ref_body);
    }
    let iref = mp4_box(b"iref", &iref_body);
    let payloads = [image.as_slice(), exif.as_slice(), xmp.as_slice()];
    let mut mdat_payload = Vec::new();
    for payload in payloads {
        mdat_payload.extend_from_slice(payload);
    }
    let mdat = mp4_box(b"mdat", &mdat_payload);
    let mut iloc_payload = vec![0; 6]; // version/flags, offset/length/base-offset sizes
    iloc_payload[4] = 0x44;
    iloc_payload.extend_from_slice(&3u16.to_be_bytes());
    for (id, payload) in (1u16..=3).zip(payloads) {
        iloc_payload.extend_from_slice(&id.to_be_bytes());
        iloc_payload.extend_from_slice(&0u16.to_be_bytes());
        iloc_payload.extend_from_slice(&1u16.to_be_bytes());
        iloc_payload.extend_from_slice(&0u32.to_be_bytes());
        iloc_payload.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    }
    let iloc = mp4_box(b"iloc", &iloc_payload);
    let mut meta_payload = vec![0; 4];
    meta_payload.extend(&hdlr);
    meta_payload.extend(&iinf);
    meta_payload.extend(&iref);
    meta_payload.extend(&iloc);
    let meta = mp4_box(b"meta", &meta_payload);
    let mdat_start = ftyp.len() + meta.len() + 8;
    let mut meta_payload = vec![0; 4];
    meta_payload.extend(hdlr);
    meta_payload.extend(iinf);
    meta_payload.extend(iref);
    // Rebuild iloc with absolute file offsets.
    let mut iloc_payload = vec![0; 6];
    iloc_payload[4] = 0x44;
    iloc_payload.extend_from_slice(&3u16.to_be_bytes());
    let mut relative = 0usize;
    for (id, payload) in (1u16..=3).zip(payloads) {
        iloc_payload.extend_from_slice(&id.to_be_bytes());
        iloc_payload.extend_from_slice(&0u16.to_be_bytes());
        iloc_payload.extend_from_slice(&1u16.to_be_bytes());
        iloc_payload.extend_from_slice(&((mdat_start + relative) as u32).to_be_bytes());
        iloc_payload.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        relative += payload.len();
    }
    meta_payload.extend(mp4_box(b"iloc", &iloc_payload));
    let meta = mp4_box(b"meta", &meta_payload);
    let mdat_start = ftyp.len() + meta.len() + 8;
    let mut data = ftyp;
    data.extend(meta);
    debug_assert_eq!(data.len() + 8, mdat_start);
    data.extend(mdat);
    data
}

fn add_audio_tag(
    path: &Path,
    tag_type: lofty::tag::TagType,
    entries: &[(&str, &str)],
    picture: bool,
) {
    use lofty::file::{AudioFile, TaggedFileExt};
    use lofty::picture::{MimeType, Picture};
    use lofty::tag::{ItemKey, Tag};
    let mut file = lofty::read_from_path(path).expect("read synthetic audio base");
    let mut tag = Tag::new(tag_type);
    for (key, value) in entries {
        tag.insert_text(ItemKey::from_key(tag_type, key), (*value).to_string());
    }
    if picture {
        tag.push_picture(Picture::new_unchecked(
            lofty::picture::PictureType::CoverFront,
            Some(MimeType::Jpeg),
            Some("synthetic cover".to_string()),
            b"\xff\xd8fake-cover\xff\xd9".to_vec(),
        ));
    }
    file.insert_tag(tag);
    file.save_to_path(path, lofty::config::WriteOptions::default())
        .expect("write synthetic audio tag");
}

fn synthetic_mp3(path: &Path) {
    let mut frames = vec![0; 834];
    frames[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x64]);
    frames[417..421].copy_from_slice(&[0xff, 0xfb, 0x90, 0x64]);
    fs::write(path, frames).expect("write synthetic MP3 frames");
    add_audio_tag(
        path,
        lofty::tag::TagType::Id3v2,
        &[
            ("TPE1", "Synthetic Artist"),
            ("TSSE", "Synthetic Encoder"),
            ("COMM", "Synthetic Comment"),
        ],
        true,
    );
}

fn synthetic_flac(path: &Path) {
    let mut data = b"fLaC".to_vec();
    data.extend_from_slice(&[0, 0, 0, 34]);
    data.extend_from_slice(&[0; 34]);
    data.extend_from_slice(&[0x81, 0, 0, 8]);
    data.extend_from_slice(&[0; 8]);
    data.extend_from_slice(&[0xff, 0xf8, 0x00, 0x00]);
    fs::write(path, data).expect("write synthetic FLAC");
    add_audio_tag(
        path,
        lofty::tag::TagType::VorbisComments,
        &[
            ("ARTIST", "Synthetic FLAC Artist"),
            ("COMMENT", "Synthetic FLAC Comment"),
        ],
        false,
    );
}

fn synthetic_wav(path: &Path) {
    let mut chunks = Vec::new();
    chunks.extend_from_slice(b"fmt ");
    chunks.extend_from_slice(&16u32.to_le_bytes());
    chunks.extend_from_slice(&1u16.to_le_bytes());
    chunks.extend_from_slice(&1u16.to_le_bytes());
    chunks.extend_from_slice(&8000u32.to_le_bytes());
    chunks.extend_from_slice(&8000u32.to_le_bytes());
    chunks.extend_from_slice(&1u16.to_le_bytes());
    chunks.extend_from_slice(&8u16.to_le_bytes());
    chunks.extend_from_slice(b"data");
    chunks.extend_from_slice(&4u32.to_le_bytes());
    chunks.extend_from_slice(&[0; 4]);
    let mut riff = b"WAVE".to_vec();
    riff.extend(chunks);
    let mut data = b"RIFF".to_vec();
    data.extend_from_slice(&(riff.len() as u32).to_le_bytes());
    data.extend(riff);
    fs::write(path, data).expect("write synthetic WAV");
    add_audio_tag(
        path,
        lofty::tag::TagType::RiffInfo,
        &[
            ("INAM", "Synthetic WAV Title"),
            ("ICMT", "Synthetic WAV Comment"),
        ],
        false,
    );
}

/// Builds a minimal valid 1x1 JPEG byte vector.
fn minimal_jpeg_bytes() -> Vec<u8> {
    vec![
        // SOI
        0xFF, 0xD8, // APP0 (JFIF)
        0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x01, 0x00, 0x48, 0x00,
        0x48, 0x00, 0x00, // DQT (table 0, all 1s)
        0xFF, 0xDB, 0x00, 0x43, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
        // SOF0 (1x1 grayscale, 8-bit)
        0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x01, 0x00, 0x01, 0x01, 0x01, 0x11, 0x00,
        // DHT (minimal DC table 0: 1 symbol of length 1 -> code 0 => value 0)
        0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // SOS
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
        // Entropy-coded data (1 byte)
        0x00, // EOI
        0xFF, 0xD9,
    ]
}

/// Builds a minimal little-endian TIFF/EXIF block containing Make ("SecretCam") and Orientation (6).
fn build_make_and_orientation_exif(make: &str, orientation: u16) -> Vec<u8> {
    let mut make_bytes = make.as_bytes().to_vec();
    make_bytes.push(0); // NUL terminator
    let make_count = make_bytes.len() as u32;
    let value_offset: u32 = 8 + 2 + (2 * 12) + 4; // header + count + 2 entries + next_ifd = 38

    let mut buf = Vec::new();
    // TIFF header: little-endian ("II"), magic 42, IFD0 offset 8
    buf.extend_from_slice(b"II");
    buf.extend_from_slice(&42u16.to_le_bytes());
    buf.extend_from_slice(&8u32.to_le_bytes());
    // IFD0: 2 entries (sorted by tag ascending)
    buf.extend_from_slice(&2u16.to_le_bytes());
    // Entry 0: Make (0x010F), type=2 (ASCII)
    buf.extend_from_slice(&0x010Fu16.to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&make_count.to_le_bytes());
    if make_count <= 4 {
        let mut inline = [0u8; 4];
        inline[..make_bytes.len()].copy_from_slice(&make_bytes);
        buf.extend_from_slice(&inline);
    } else {
        buf.extend_from_slice(&value_offset.to_le_bytes());
    }
    // Entry 1: Orientation (0x0112), type=3 (SHORT), count=1
    buf.extend_from_slice(&0x0112u16.to_le_bytes());
    buf.extend_from_slice(&3u16.to_le_bytes());
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(&orientation.to_le_bytes());
    buf.extend_from_slice(&[0u8, 0u8]);
    // Next IFD offset: 0 (none)
    buf.extend_from_slice(&0u32.to_le_bytes());
    // Out-of-line value area for Make
    if make_count > 4 {
        buf.extend_from_slice(&make_bytes);
    }
    buf
}

fn create_dirty_jpeg(path: &Path) {
    let mut jpeg = Jpeg::from_bytes(Bytes::from(minimal_jpeg_bytes())).expect("parse base JPEG");
    let exif = build_make_and_orientation_exif("SecretCam", 6);
    jpeg.set_exif(Some(Bytes::from(exif)));
    jpeg.segments_mut().insert(
        1,
        JpegSegment::new_with_contents(markers::COM, Bytes::from_static(b"Taken by Alice at home")),
    );

    let mut out = Vec::new();
    jpeg.encoder()
        .write_to(&mut out)
        .expect("encode dirty JPEG");
    fs::write(path, out).expect("write dirty JPEG");
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

/// Builds a minimal valid 1x1 RGBA PNG byte vector.
fn minimal_png_bytes() -> Vec<u8> {
    let mut out = Vec::new();
    // PNG signature
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    // IHDR: 1x1, 8-bit, RGB (2), compression 0, filter 0, interlace 0
    let ihdr: [u8; 13] = [
        0x00, 0x00, 0x00, 0x01, // width = 1
        0x00, 0x00, 0x00, 0x01, // height = 1
        0x08, // bit depth
        0x02, // color type RGB
        0x00, // compression
        0x00, // filter
        0x00, // interlace
    ];
    push_png_chunk(&mut out, b"IHDR", &ihdr);
    // IDAT: valid zlib stream for scanline [0x00, 0xFF, 0x00, 0x00] (filter 0 + 1 red pixel)
    let idat: [u8; 12] = [
        0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00,
    ];
    push_png_chunk(&mut out, b"IDAT", &idat);
    // IEND
    push_png_chunk(&mut out, b"IEND", &[]);
    out
}

fn create_dirty_png(path: &Path) {
    let mut png = Png::from_bytes(Bytes::from(minimal_png_bytes())).expect("parse base PNG");
    let insert_pos = png.chunks().len().saturating_sub(1);
    png.chunks_mut().insert(
        insert_pos,
        PngChunk::new(*b"tEXt", Bytes::from_static(b"Author\0Jane Doe")),
    );
    png.chunks_mut().insert(
        insert_pos + 1,
        PngChunk::new(
            *b"tIME",
            Bytes::from_static(&[0x07, 0xE8, 0x05, 0x0C, 0x0E, 0x1E, 0x00]),
        ),
    );

    let mut out = Vec::new();
    png.encoder().write_to(&mut out).expect("encode dirty PNG");
    fs::write(path, out).expect("write dirty PNG");
}

fn create_dirty_pdf(path: &Path) {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );

    let xmp_bytes = b"<?xpacket begin='' id='W5M0MpCehiHzreSzNTczkc9d'?><x:xmpmeta xmlns:x='adobe:ns:meta/'><dc:creator>John Secret</dc:creator></x:xmpmeta><?xpacket end='w'?>".to_vec();
    let xmp_stream = Stream::new(
        dictionary! {
            "Type" => "Metadata",
            "Subtype" => "XML",
        },
        xmp_bytes,
    );
    let xmp_id = doc.add_object(xmp_stream);

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Metadata" => xmp_id,
    });
    doc.trailer.set("Root", catalog_id);

    let info_id = doc.add_object(dictionary! {
        "Author" => Object::string_literal("John Secret"),
        "Creator" => Object::string_literal("LeakyApp"),
        "Producer" => Object::string_literal("PDFGen"),
    });
    doc.trailer.set("Info", info_id);

    doc.save(path).expect("save dirty PDF");
}

fn create_dirty_docx(path: &Path) {
    let file = File::create(path).expect("create docx file");
    let mut zip = ZipWriter::new(file);
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("[Content_Types].xml", deflated)
        .expect("start content types");
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"></Types>"#,
    )
    .expect("write content types");

    zip.start_file("word/document.xml", deflated)
        .expect("start document.xml");
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello world</w:t></w:r></w:p></w:body></w:document>"#,
    )
    .expect("write document.xml");

    zip.start_file("docProps/core.xml", deflated)
        .expect("start core.xml");
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:creator>Alice</dc:creator><cp:lastModifiedBy>Bob</cp:lastModifiedBy></cp:coreProperties>"#,
    )
    .expect("write core.xml");

    zip.start_file("docProps/app.xml", deflated)
        .expect("start app.xml");
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Company>Acme Corp</Company></Properties>"#,
    )
    .expect("write app.xml");

    zip.start_file("docProps/thumbnail.jpeg", deflated)
        .expect("start thumbnail");
    zip.write_all(&minimal_jpeg_bytes())
        .expect("write thumbnail");

    zip.finish().expect("finish docx zip");
}

fn create_dirty_odt(path: &Path) {
    let file = File::create(path).expect("create odt file");
    let mut zip = ZipWriter::new(file);
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("mimetype", stored).expect("start mimetype");
    zip.write_all(b"application/vnd.oasis.opendocument.text")
        .expect("write mimetype");

    zip.start_file("content.xml", deflated)
        .expect("start content.xml");
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"><office:body><office:text><text:p>ODT body</text:p></office:text></office:body></office:document-content>"#,
    )
    .expect("write content.xml");

    zip.start_file("meta.xml", deflated)
        .expect("start meta.xml");
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:meta><dc:creator>Charlie</dc:creator></office:meta></office:document-meta>"#,
    )
    .expect("write meta.xml");

    zip.finish().expect("finish odt zip");
}

#[test]
fn test_jpeg_exif_comment_and_orientation_clean() {
    let tmp = TempDir::new().expect("tempdir");
    let input = tmp.path().join("photo.jpg");
    create_dirty_jpeg(&input);
    let original_bytes = fs::read(&input).expect("read original JPEG");

    let registry = HandlerRegistry::with_default_handlers();
    let report = inspect_file(&input, &registry).expect("inspect dirty JPEG");
    assert_eq!(report.format, FormatKind::Jpeg);
    assert_eq!(report.risk, RiskLevel::High);
    assert!(report.error.is_none());
    assert!(report
        .entries
        .iter()
        .any(|e| e.key == "EXIF:Make" && e.value.contains("SecretCam")));
    assert!(report
        .entries
        .iter()
        .any(|e| e.key == "JPEG:Comment" && e.value.contains("Taken by Alice at home")));
    assert!(report.entries.iter().any(|e| e.key == "EXIF:Orientation"));

    // Clean with keep_orientation: true
    let out_keep = tmp.path().join("clean_keep");
    let opts_keep = CleanOptions {
        mode: CleanMode::SafeCopy,
        output_dir: Some(out_keep.clone()),
        keep_orientation: true,
        dry_run: false,
        ..Default::default()
    };
    let clean_report = clean_file(&input, tmp.path(), &registry, &opts_keep).expect("clean JPEG");
    assert_eq!(fs::read(&input).expect("re-read original"), original_bytes);
    assert!(clean_report.output_path.exists());

    let cleaned_bytes = fs::read(&clean_report.output_path).expect("read cleaned JPEG");
    Jpeg::from_bytes(Bytes::from(cleaned_bytes)).expect("cleaned JPEG must be valid");

    let after_keep = inspect_file(&clean_report.output_path, &registry).expect("inspect cleaned");
    assert!(after_keep.risk <= RiskLevel::Low);
    assert!(!after_keep.entries.iter().any(|e| e.key == "JPEG:Comment"));
    assert!(!after_keep.entries.iter().any(|e| e.key == "EXIF:Make"));
    assert!(after_keep
        .entries
        .iter()
        .any(|e| e.key == "EXIF:Orientation"));

    // Clean with keep_orientation: false
    let out_strip = tmp.path().join("clean_strip");
    let opts_strip = CleanOptions {
        mode: CleanMode::SafeCopy,
        output_dir: Some(out_strip),
        keep_orientation: false,
        dry_run: false,
        ..Default::default()
    };
    let strip_report =
        clean_file(&input, tmp.path(), &registry, &opts_strip).expect("clean JPEG strip");
    let after_strip = inspect_file(&strip_report.output_path, &registry).expect("inspect stripped");
    assert_eq!(after_strip.risk, RiskLevel::Clean);
    assert!(after_strip.entries.is_empty());
}

#[test]
fn test_png_text_and_time_clean() {
    let tmp = TempDir::new().expect("tempdir");
    let input = tmp.path().join("image.png");
    create_dirty_png(&input);

    let registry = HandlerRegistry::with_default_handlers();
    let report = inspect_file(&input, &registry).expect("inspect dirty PNG");
    assert_eq!(report.format, FormatKind::Png);
    assert_eq!(report.risk, RiskLevel::High);
    assert!(report.error.is_none());
    assert!(report
        .entries
        .iter()
        .any(|e| e.key.contains("Author") && e.value.contains("Jane Doe")));
    assert!(report.entries.iter().any(|e| e.key.contains("tIME")));

    let out_dir = tmp.path().join("out");
    let opts = CleanOptions {
        mode: CleanMode::SafeCopy,
        output_dir: Some(out_dir),
        keep_orientation: true,
        dry_run: false,
        ..Default::default()
    };
    let clean_report = clean_file(&input, tmp.path(), &registry, &opts).expect("clean PNG");
    let cleaned_bytes = fs::read(&clean_report.output_path).expect("read cleaned PNG");
    Png::from_bytes(Bytes::from(cleaned_bytes)).expect("cleaned PNG must be valid");

    let after = inspect_file(&clean_report.output_path, &registry).expect("inspect cleaned PNG");
    assert_eq!(after.risk, RiskLevel::Clean);
    assert_eq!(after.removable_count(), 0);
}

#[test]
fn test_pdf_info_xmp_and_incremental_warning() {
    let tmp = TempDir::new().expect("tempdir");
    let input = tmp.path().join("secret.pdf");
    create_dirty_pdf(&input);

    let registry = HandlerRegistry::with_default_handlers();
    let report = inspect_file(&input, &registry).expect("inspect dirty PDF");
    assert_eq!(report.format, FormatKind::Pdf);
    assert_eq!(report.risk, RiskLevel::High);
    assert!(report.error.is_none());
    assert!(report
        .entries
        .iter()
        .any(|e| e.key == "PDF:Author" && e.value.contains("John Secret")));
    assert!(report
        .entries
        .iter()
        .any(|e| e.key == "PDF:Creator" && e.value.contains("LeakyApp")));
    assert!(report.entries.iter().any(|e| e.key == "PDF:XMP_Metadata"));

    let out_dir = tmp.path().join("out");
    let opts = CleanOptions {
        mode: CleanMode::SafeCopy,
        output_dir: Some(out_dir),
        keep_orientation: true,
        dry_run: false,
        ..Default::default()
    };
    let clean_report = clean_file(&input, tmp.path(), &registry, &opts).expect("clean PDF");
    Document::load(&clean_report.output_path).expect("cleaned PDF must load cleanly");

    let after = inspect_file(&clean_report.output_path, &registry).expect("inspect cleaned PDF");
    assert_eq!(after.risk, RiskLevel::Clean);
    assert!(after.entries.is_empty());

    // Incremental update detection warning
    let inc_path = tmp.path().join("incremental.pdf");
    let mut raw = fs::read(&input).expect("read dirty PDF");
    raw.extend_from_slice(b"\n%%EOF\n");
    fs::write(&inc_path, raw).expect("write incremental PDF");

    let inc_report = inspect_file(&inc_path, &registry).expect("inspect incremental PDF");
    assert!(inc_report
        .warnings
        .iter()
        .any(|w| w.contains("Incremental update")));

    // Regression test: PDF 1.5+ with CrossReferenceStream + /DecodeParms + stale /Prev
    let crs_pdf = tmp.path().join("modern_crs.pdf");
    {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        let pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        };
        doc.objects.insert(pages_id, Object::Dictionary(pages));
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        let info_id = doc.add_object(dictionary! {
            "Author" => Object::string_literal("Modern Author"),
            "Producer" => Object::string_literal("PDF 1.5 Generator"),
        });
        doc.trailer.set("Root", catalog_id);
        doc.trailer.set("Info", info_id);
        doc.trailer.set(
            "DecodeParms",
            dictionary! { "Columns" => 5, "Predictor" => 12 },
        );
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceStream;
        // Write valid PDF 1.5 without DecodeParms mismatch on initial load by saving clean first,
        // then test loading & cleaning a CRS PDF.
        doc.trailer.remove(b"DecodeParms");
        doc.save(&crs_pdf).expect("save CRS pdf");
    }
    let crs_out = tmp.path().join("clean_crs");
    let crs_clean = clean_file(
        &crs_pdf,
        tmp.path(),
        &registry,
        &CleanOptions {
            mode: CleanMode::SafeCopy,
            output_dir: Some(crs_out),
            keep_orientation: true,
            dry_run: false,
            ..Default::default()
        },
    )
    .expect("clean CRS PDF must succeed without Invalid file trailer");
    let crs_after = inspect_file(&crs_clean.output_path, &registry).expect("re-inspect CRS PDF");
    assert!(crs_after.error.is_none());
    assert_eq!(crs_after.risk, RiskLevel::Clean);
    assert!(crs_after.entries.is_empty());
}

#[test]
fn test_docx_and_odt_clean() {
    let tmp = TempDir::new().expect("tempdir");
    let registry = HandlerRegistry::with_default_handlers();

    // DOCX
    let docx_in = tmp.path().join("doc.docx");
    create_dirty_docx(&docx_in);
    let docx_report = inspect_file(&docx_in, &registry).expect("inspect dirty DOCX");
    assert_eq!(docx_report.format, FormatKind::Office);
    assert_eq!(docx_report.risk, RiskLevel::High);
    assert!(docx_report
        .entries
        .iter()
        .any(|e| e.key.contains("creator") && e.value == "Alice"));
    assert!(docx_report
        .entries
        .iter()
        .any(|e| e.key.contains("Company") && e.value == "Acme Corp"));
    assert!(docx_report
        .entries
        .iter()
        .any(|e| e.key.contains("thumbnail")));

    let out_dir = tmp.path().join("out");
    let opts = CleanOptions {
        mode: CleanMode::SafeCopy,
        output_dir: Some(out_dir.clone()),
        keep_orientation: true,
        dry_run: false,
        ..Default::default()
    };
    let docx_clean = clean_file(&docx_in, tmp.path(), &registry, &opts).expect("clean DOCX");
    {
        let file = File::open(&docx_clean.output_path).expect("open cleaned DOCX");
        let mut archive = ZipArchive::new(file).expect("open cleaned DOCX zip");
        assert!(archive.by_name("docProps/thumbnail.jpeg").is_err());
        let mut doc_xml = String::new();
        archive
            .by_name("word/document.xml")
            .expect("word/document.xml intact")
            .read_to_string(&mut doc_xml)
            .expect("read document.xml");
        assert!(doc_xml.contains("Hello world"));
    }
    let docx_after = inspect_file(&docx_clean.output_path, &registry).expect("inspect clean DOCX");
    assert_eq!(docx_after.risk, RiskLevel::Clean);
    assert!(docx_after.entries.is_empty());

    // ODT
    let odt_in = tmp.path().join("doc.odt");
    create_dirty_odt(&odt_in);
    let odt_report = inspect_file(&odt_in, &registry).expect("inspect dirty ODT");
    assert_eq!(odt_report.format, FormatKind::OpenDocument);
    assert_eq!(odt_report.risk, RiskLevel::High);
    assert!(odt_report
        .entries
        .iter()
        .any(|e| e.key.contains("creator") && e.value == "Charlie"));

    let odt_clean = clean_file(&odt_in, tmp.path(), &registry, &opts).expect("clean ODT");
    {
        let file = File::open(&odt_clean.output_path).expect("open cleaned ODT");
        let mut archive = ZipArchive::new(file).expect("open cleaned ODT zip");
        let mimetype = archive.by_name("mimetype").expect("mimetype present");
        assert_eq!(mimetype.compression(), CompressionMethod::Stored);
        drop(mimetype);

        let mut content_xml = String::new();
        archive
            .by_name("content.xml")
            .expect("content.xml intact")
            .read_to_string(&mut content_xml)
            .expect("read content.xml");
        assert!(content_xml.contains("ODT body"));
    }
    let odt_after = inspect_file(&odt_clean.output_path, &registry).expect("inspect clean ODT");
    assert_eq!(odt_after.risk, RiskLevel::Clean);
    assert!(odt_after.entries.is_empty());
}

#[test]
fn test_cli_scan_clean_verify_and_dry_run() {
    let tmp = TempDir::new().expect("tempdir");
    let data_dir = tmp.path().join("dirty");
    fs::create_dir_all(&data_dir).expect("create dirty dir");
    create_dirty_png(&data_dir.join("a.png"));
    create_dirty_pdf(&data_dir.join("b.pdf"));
    create_dirty_docx(&data_dir.join("c.docx"));

    // scan --json
    let scan_output = Command::cargo_bin("metastrip")
        .expect("find metastrip binary")
        .args(["scan", "--json"])
        .arg(&data_dir)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let parsed: Value = serde_json::from_slice(&scan_output).expect("valid scan JSON");
    let arr = parsed.as_array().expect("scan JSON must be an array");
    assert_eq!(arr.len(), 3);

    // verify fails on dirty files (exit code 1)
    Command::cargo_bin("metastrip")
        .expect("find metastrip binary")
        .arg("verify")
        .arg(&data_dir)
        .assert()
        .code(1);

    // clean --dry-run does not create metastrip_clean
    Command::cargo_bin("metastrip")
        .expect("find metastrip binary")
        .args(["clean", "--dry-run"])
        .arg(&data_dir)
        .assert()
        .success();
    assert!(!data_dir.join("metastrip_clean").exists());

    // clean --out-dir <out> creates cleaned files and verify passes
    let out_dir = tmp.path().join("cleaned");
    Command::cargo_bin("metastrip")
        .expect("find metastrip binary")
        .arg("clean")
        .arg("--out-dir")
        .arg(&out_dir)
        .arg(&data_dir)
        .assert()
        .success();

    assert!(out_dir.join("a.png").exists());
    assert!(out_dir.join("b.pdf").exists());
    assert!(out_dir.join("c.docx").exists());

    Command::cargo_bin("metastrip")
        .expect("find metastrip binary")
        .arg("verify")
        .arg(&out_dir)
        .assert()
        .code(0);
}

/// Builds a little-endian TIFF/EXIF block containing Make, Model, Orientation, and Software.
fn build_multi_tag_exif(make: &str, model: &str, software: &str, orientation: u16) -> Vec<u8> {
    let mut make_bytes = make.as_bytes().to_vec();
    make_bytes.push(0);
    let mut model_bytes = model.as_bytes().to_vec();
    model_bytes.push(0);
    let mut software_bytes = software.as_bytes().to_vec();
    software_bytes.push(0);

    let mut buf = Vec::new();
    // TIFF header: little-endian ("II"), magic 42, IFD0 offset 8
    buf.extend_from_slice(b"II");
    buf.extend_from_slice(&42u16.to_le_bytes());
    buf.extend_from_slice(&8u32.to_le_bytes());
    // IFD0: 4 entries (sorted by tag ascending: 0x010F, 0x0110, 0x0112, 0x0131)
    buf.extend_from_slice(&4u16.to_le_bytes());

    let mut extra = Vec::new();
    let base_offset: u32 = 8 + 2 + (4 * 12) + 4;

    let mut write_ascii = |buf: &mut Vec<u8>, tag: u16, value: &[u8]| {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes()); // ASCII
        buf.extend_from_slice(&(value.len() as u32).to_le_bytes());
        if value.len() <= 4 {
            let mut inline = [0u8; 4];
            inline[..value.len()].copy_from_slice(value);
            buf.extend_from_slice(&inline);
        } else {
            let offset = base_offset + extra.len() as u32;
            buf.extend_from_slice(&offset.to_le_bytes());
            extra.extend_from_slice(value);
            if extra.len() % 2 != 0 {
                extra.push(0);
            }
        }
    };

    write_ascii(&mut buf, 0x010F, &make_bytes);
    write_ascii(&mut buf, 0x0110, &model_bytes);

    // Orientation (0x0112), type=3 (SHORT), count=1
    buf.extend_from_slice(&0x0112u16.to_le_bytes());
    buf.extend_from_slice(&3u16.to_le_bytes());
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(&orientation.to_le_bytes());
    buf.extend_from_slice(&[0u8, 0u8]);

    write_ascii(&mut buf, 0x0131, &software_bytes);

    // Next IFD offset: 0 (none)
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&extra);
    buf
}

fn create_selective_dirty_jpeg(path: &Path) {
    let mut jpeg = Jpeg::from_bytes(Bytes::from(minimal_jpeg_bytes())).expect("parse base JPEG");
    let exif = build_multi_tag_exif("SecretCam", "ModelX", "PhotoApp 1.0", 6);
    jpeg.set_exif(Some(Bytes::from(exif)));
    jpeg.segments_mut().insert(
        1,
        JpegSegment::new_with_contents(markers::COM, Bytes::from_static(b"Taken by Alice at home")),
    );

    let mut out = Vec::new();
    jpeg.encoder()
        .write_to(&mut out)
        .expect("encode dirty JPEG");
    fs::write(path, out).expect("write dirty JPEG");
}

fn create_selective_dirty_png(path: &Path) {
    let mut png = Png::from_bytes(Bytes::from(minimal_png_bytes())).expect("parse base PNG");
    let insert_pos = png.chunks().len().saturating_sub(1);
    png.chunks_mut().insert(
        insert_pos,
        PngChunk::new(*b"tEXt", Bytes::from_static(b"Author\0Jane Doe")),
    );
    png.chunks_mut().insert(
        insert_pos + 1,
        PngChunk::new(*b"tEXt", Bytes::from_static(b"Software\0SecretEditor")),
    );
    png.chunks_mut().insert(
        insert_pos + 2,
        PngChunk::new(
            *b"tIME",
            Bytes::from_static(&[0x07, 0xE8, 0x05, 0x0C, 0x0E, 0x1E, 0x00]),
        ),
    );

    let mut out = Vec::new();
    png.encoder().write_to(&mut out).expect("encode dirty PNG");
    fs::write(path, out).expect("write dirty PNG");
}

fn create_selective_dirty_pdf(path: &Path) {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );

    let xmp_bytes = b"<?xpacket begin='' id='W5M0MpCehiHzreSzNTczkc9d'?><x:xmpmeta xmlns:x='adobe:ns:meta/'><dc:creator>John Secret</dc:creator></x:xmpmeta><?xpacket end='w'?>".to_vec();
    let xmp_stream = Stream::new(
        dictionary! {
            "Type" => "Metadata",
            "Subtype" => "XML",
        },
        xmp_bytes,
    );
    let xmp_id = doc.add_object(xmp_stream);

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Metadata" => xmp_id,
    });
    doc.trailer.set("Root", catalog_id);

    let info_id = doc.add_object(dictionary! {
        "Title" => Object::string_literal("Public Report"),
        "Author" => Object::string_literal("John Secret"),
        "Producer" => Object::string_literal("PDFGen"),
    });
    doc.trailer.set("Info", info_id);

    doc.save(path).expect("save selective dirty PDF");
}

fn create_selective_dirty_docx(path: &Path) {
    let file = File::create(path).expect("create docx file");
    let mut zip = ZipWriter::new(file);
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("[Content_Types].xml", deflated)
        .expect("start content types");
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"></Types>"#,
    )
    .expect("write content types");

    zip.start_file("word/document.xml", deflated)
        .expect("start document.xml");
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello world</w:t></w:r></w:p></w:body></w:document>"#,
    )
    .expect("write document.xml");

    zip.start_file("docProps/core.xml", deflated)
        .expect("start core.xml");
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Public Spec</dc:title><dc:creator>Alice</dc:creator><cp:lastModifiedBy>Bob</cp:lastModifiedBy></cp:coreProperties>"#,
    )
    .expect("write core.xml");

    zip.start_file("docProps/app.xml", deflated)
        .expect("start app.xml");
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Company>Acme Corp</Company><Application>Word</Application></Properties>"#,
    )
    .expect("write app.xml");

    zip.start_file("docProps/thumbnail.jpeg", deflated)
        .expect("start thumbnail");
    zip.write_all(&minimal_jpeg_bytes())
        .expect("write thumbnail");

    zip.finish().expect("finish docx zip");
}

fn create_selective_dirty_odt(path: &Path) {
    let file = File::create(path).expect("create odt file");
    let mut zip = ZipWriter::new(file);
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("mimetype", stored).expect("start mimetype");
    zip.write_all(b"application/vnd.oasis.opendocument.text")
        .expect("write mimetype");

    zip.start_file("content.xml", deflated)
        .expect("start content.xml");
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"><office:body><office:text><text:p>ODT body</text:p></office:text></office:body></office:document-content>"#,
    )
    .expect("write content.xml");

    zip.start_file("meta.xml", deflated)
        .expect("start meta.xml");
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0"><office:meta><dc:title>ODT Title</dc:title><meta:initial-creator>Charlie</meta:initial-creator><dc:creator>Dana</dc:creator></office:meta></office:document-meta>"#,
    )
    .expect("write meta.xml");

    zip.finish().expect("finish odt zip");
}

#[test]
fn test_jpeg_selective_keep_exif_and_comment() {
    let tmp = TempDir::new().expect("tempdir");
    let input = tmp.path().join("selective.jpg");
    create_selective_dirty_jpeg(&input);

    let registry = HandlerRegistry::with_default_handlers();
    let before = inspect_file(&input, &registry).expect("inspect dirty JPEG");
    assert!(before.entries.iter().any(|e| e.key == "EXIF:Make"));
    assert!(before.entries.iter().any(|e| e.key == "EXIF:Model"));
    assert!(before.entries.iter().any(|e| e.key == "EXIF:Software"));
    assert!(before.entries.iter().any(|e| e.key == "EXIF:Orientation"));
    assert!(before.entries.iter().any(|e| e.key == "JPEG:Comment"));

    let keep_keys: HashSet<String> = ["EXIF:Make", "JPEG:Comment"]
        .into_iter()
        .map(String::from)
        .collect();

    // Dry run reports exact removed_count and remaining_entries
    let dry_out = tmp.path().join("dry");
    let dry_opts = CleanOptions {
        mode: CleanMode::SafeCopy,
        output_dir: Some(dry_out.clone()),
        keep_orientation: false,
        dry_run: true,
        keep_keys: keep_keys.clone(),
    };
    let dry_report = clean_file(&input, tmp.path(), &registry, &dry_opts).expect("dry run JPEG");
    assert!(dry_report.dry_run);
    assert_eq!(dry_report.removed_count, 3);
    let dry_remaining: HashSet<&str> = dry_report
        .remaining_entries
        .iter()
        .map(|e| e.key.as_str())
        .collect();
    assert_eq!(dry_remaining, HashSet::from(["EXIF:Make", "JPEG:Comment"]));
    assert!(!dry_report.output_path.exists());

    // Real clean preserves EXIF:Make and JPEG:Comment, strips Model, Software, Orientation
    let out_dir = tmp.path().join("cleaned");
    let opts = CleanOptions {
        mode: CleanMode::SafeCopy,
        output_dir: Some(out_dir),
        keep_orientation: false,
        dry_run: false,
        keep_keys,
    };
    let clean_report = clean_file(&input, tmp.path(), &registry, &opts).expect("clean JPEG");
    let cleaned_bytes = fs::read(&clean_report.output_path).expect("read cleaned JPEG");
    Jpeg::from_bytes(Bytes::from(cleaned_bytes)).expect("cleaned JPEG must be valid");

    let after = inspect_file(&clean_report.output_path, &registry).expect("inspect cleaned JPEG");
    assert!(after
        .entries
        .iter()
        .any(|e| e.key == "EXIF:Make" && e.value.contains("SecretCam")));
    assert!(after
        .entries
        .iter()
        .any(|e| e.key == "JPEG:Comment" && e.value.contains("Taken by Alice at home")));
    assert!(!after.entries.iter().any(|e| e.key == "EXIF:Model"));
    assert!(!after.entries.iter().any(|e| e.key == "EXIF:Software"));
    assert!(!after.entries.iter().any(|e| e.key == "EXIF:Orientation"));
}

#[test]
fn test_png_selective_keep_text_and_time() {
    let tmp = TempDir::new().expect("tempdir");
    let input = tmp.path().join("selective.png");
    create_selective_dirty_png(&input);

    let registry = HandlerRegistry::with_default_handlers();
    let before = inspect_file(&input, &registry).expect("inspect dirty PNG");
    assert!(before.entries.iter().any(|e| e.key == "PNG:tEXt:Author"));
    assert!(before.entries.iter().any(|e| e.key == "PNG:tEXt:Software"));
    assert!(before.entries.iter().any(|e| e.key == "PNG:tIME"));

    let keep_keys: HashSet<String> = ["PNG:tEXt:Author", "PNG:tIME"]
        .into_iter()
        .map(String::from)
        .collect();
    let opts = CleanOptions {
        mode: CleanMode::SafeCopy,
        output_dir: Some(tmp.path().join("out")),
        keep_orientation: false,
        dry_run: false,
        keep_keys,
    };
    let clean_report = clean_file(&input, tmp.path(), &registry, &opts).expect("clean PNG");
    let cleaned_bytes = fs::read(&clean_report.output_path).expect("read cleaned PNG");
    Png::from_bytes(Bytes::from(cleaned_bytes)).expect("cleaned PNG must be valid");

    let after = inspect_file(&clean_report.output_path, &registry).expect("inspect cleaned PNG");
    assert!(after
        .entries
        .iter()
        .any(|e| e.key == "PNG:tEXt:Author" && e.value.contains("Jane Doe")));
    assert!(after.entries.iter().any(|e| e.key == "PNG:tIME"));
    assert!(!after.entries.iter().any(|e| e.key == "PNG:tEXt:Software"));
}

#[test]
fn test_pdf_selective_keep_info_and_xmp() {
    let tmp = TempDir::new().expect("tempdir");
    let input = tmp.path().join("selective.pdf");
    create_selective_dirty_pdf(&input);

    let registry = HandlerRegistry::with_default_handlers();
    let before = inspect_file(&input, &registry).expect("inspect dirty PDF");
    assert!(before.entries.iter().any(|e| e.key == "PDF:Title"));
    assert!(before.entries.iter().any(|e| e.key == "PDF:Author"));
    assert!(before.entries.iter().any(|e| e.key == "PDF:Producer"));
    assert!(before.entries.iter().any(|e| e.key == "PDF:XMP_Metadata"));

    // Keep PDF:Title and PDF:XMP_Metadata
    let opts_both = CleanOptions {
        mode: CleanMode::SafeCopy,
        output_dir: Some(tmp.path().join("out_both")),
        keep_orientation: false,
        dry_run: false,
        keep_keys: ["PDF:Title", "PDF:XMP_Metadata"]
            .into_iter()
            .map(String::from)
            .collect(),
    };
    let report_both =
        clean_file(&input, tmp.path(), &registry, &opts_both).expect("clean PDF both");
    Document::load(&report_both.output_path).expect("cleaned PDF must load");
    let after_both = inspect_file(&report_both.output_path, &registry).expect("inspect PDF both");
    assert!(after_both
        .entries
        .iter()
        .any(|e| e.key == "PDF:Title" && e.value.contains("Public Report")));
    assert!(after_both
        .entries
        .iter()
        .any(|e| e.key == "PDF:XMP_Metadata"));
    assert!(!after_both.entries.iter().any(|e| e.key == "PDF:Author"));
    assert!(!after_both.entries.iter().any(|e| e.key == "PDF:Producer"));

    // Keep ONLY PDF:Title (strip XMP as well)
    let opts_title_only = CleanOptions {
        mode: CleanMode::SafeCopy,
        output_dir: Some(tmp.path().join("out_title")),
        keep_orientation: false,
        dry_run: false,
        keep_keys: ["PDF:Title"].into_iter().map(String::from).collect(),
    };
    let report_title =
        clean_file(&input, tmp.path(), &registry, &opts_title_only).expect("clean PDF title only");
    Document::load(&report_title.output_path).expect("cleaned PDF must load");
    let after_title =
        inspect_file(&report_title.output_path, &registry).expect("inspect PDF title only");
    assert!(after_title
        .entries
        .iter()
        .any(|e| e.key == "PDF:Title" && e.value.contains("Public Report")));
    assert!(!after_title
        .entries
        .iter()
        .any(|e| e.key == "PDF:XMP_Metadata"));
    assert!(!after_title.entries.iter().any(|e| e.key == "PDF:Author"));
    assert!(!after_title.entries.iter().any(|e| e.key == "PDF:Producer"));
}

#[test]
fn test_office_and_odf_selective_keep() {
    let tmp = TempDir::new().expect("tempdir");
    let registry = HandlerRegistry::with_default_handlers();

    // DOCX: keep core:title and docProps:thumbnail
    let docx_in = tmp.path().join("selective.docx");
    create_selective_dirty_docx(&docx_in);
    let docx_opts = CleanOptions {
        mode: CleanMode::SafeCopy,
        output_dir: Some(tmp.path().join("out_docx")),
        keep_orientation: false,
        dry_run: false,
        keep_keys: ["core:title", "docProps:thumbnail"]
            .into_iter()
            .map(String::from)
            .collect(),
    };
    let docx_clean = clean_file(&docx_in, tmp.path(), &registry, &docx_opts).expect("clean DOCX");
    let docx_after = inspect_file(&docx_clean.output_path, &registry).expect("inspect DOCX");
    assert!(docx_after
        .entries
        .iter()
        .any(|e| e.key == "core:title" && e.value == "Public Spec"));
    assert!(docx_after
        .entries
        .iter()
        .any(|e| e.key == "docProps:thumbnail"));
    assert!(!docx_after.entries.iter().any(|e| e.key == "core:creator"));
    assert!(!docx_after.entries.iter().any(|e| e.key.starts_with("app:")));

    // ODT: keep meta:title
    let odt_in = tmp.path().join("selective.odt");
    create_selective_dirty_odt(&odt_in);
    let odt_opts = CleanOptions {
        mode: CleanMode::SafeCopy,
        output_dir: Some(tmp.path().join("out_odt")),
        keep_orientation: false,
        dry_run: false,
        keep_keys: ["meta:title"].into_iter().map(String::from).collect(),
    };
    let odt_clean = clean_file(&odt_in, tmp.path(), &registry, &odt_opts).expect("clean ODT");
    let odt_after = inspect_file(&odt_clean.output_path, &registry).expect("inspect ODT");
    assert!(odt_after
        .entries
        .iter()
        .any(|e| e.key == "meta:title" && e.value == "ODT Title"));
    assert!(!odt_after
        .entries
        .iter()
        .any(|e| e.key == "meta:initial-creator"));
    assert!(!odt_after.entries.iter().any(|e| e.key == "meta:creator"));
}

#[test]
fn test_cli_clean_with_keep_flag() {
    let tmp = TempDir::new().expect("tempdir");
    let data_dir = tmp.path().join("dirty");
    fs::create_dir_all(&data_dir).expect("create dirty dir");
    create_selective_dirty_pdf(&data_dir.join("doc.pdf"));
    create_selective_dirty_jpeg(&data_dir.join("pic.jpg"));

    let out_dir = tmp.path().join("cleaned");
    Command::cargo_bin("metastrip")
        .expect("find metastrip binary")
        .args(["clean", "--out-dir"])
        .arg(&out_dir)
        .args(["--keep", "PDF:Title", "--keep", "JPEG:Comment"])
        .arg(&data_dir)
        .assert()
        .success();

    let registry = HandlerRegistry::with_default_handlers();

    let pdf_after = inspect_file(&out_dir.join("doc.pdf"), &registry).expect("inspect cleaned PDF");
    assert!(pdf_after
        .entries
        .iter()
        .any(|e| e.key == "PDF:Title" && e.value.contains("Public Report")));
    assert!(!pdf_after.entries.iter().any(|e| e.key == "PDF:Author"));
    assert!(!pdf_after.entries.iter().any(|e| e.key == "PDF:Producer"));
    assert!(!pdf_after
        .entries
        .iter()
        .any(|e| e.key == "PDF:XMP_Metadata"));

    let jpg_after =
        inspect_file(&out_dir.join("pic.jpg"), &registry).expect("inspect cleaned JPEG");
    assert!(jpg_after
        .entries
        .iter()
        .any(|e| e.key == "JPEG:Comment" && e.value.contains("Taken by Alice at home")));
    assert!(!jpg_after.entries.iter().any(|e| e.key == "EXIF:Make"));
    assert!(!jpg_after.entries.iter().any(|e| e.key == "EXIF:Model"));
    assert!(!jpg_after.entries.iter().any(|e| e.key == "EXIF:Software"));
}

#[test]
fn test_audio_mp3_flac_wav_clean_and_selective_keep() {
    use lofty::tag::TagType;
    let tmp = TempDir::new().expect("tempdir");
    let registry = HandlerRegistry::with_default_handlers();
    let mp3 = tmp.path().join("dirty.mp3");
    synthetic_mp3(&mp3);
    let before = inspect_file(&mp3, &registry).expect("inspect MP3");
    for key in [
        "ID3v2:TrackArtist",
        "ID3v2:EncoderSettings",
        "ID3v2:Comment",
        "ID3v2:Picture:CoverFront",
    ] {
        assert!(
            before.entries.iter().any(|entry| entry.key == key),
            "missing {key}: {:?}",
            before.entries
        );
    }
    let full = clean_file(
        &mp3,
        tmp.path(),
        &registry,
        &clean_opts(&tmp.path().join("mp3-full"), &[]),
    )
    .expect("clean MP3");
    let full_after = inspect_file(&full.output_path, &registry).expect("inspect cleaned MP3");
    assert!(full_after.entries.is_empty(), "{:?}", full_after.entries);
    let selective = clean_file(
        &mp3,
        tmp.path(),
        &registry,
        &clean_opts(&tmp.path().join("mp3-selective"), &["ID3v2:TrackArtist"]),
    )
    .expect("selectively clean MP3");
    let after = inspect_file(&selective.output_path, &registry).expect("inspect selective MP3");
    assert_eq!(
        after
            .entries
            .iter()
            .map(|entry| entry.key.as_str())
            .collect::<Vec<_>>(),
        ["ID3v2:TrackArtist"]
    );

    let flac = tmp.path().join("dirty.flac");
    synthetic_flac(&flac);
    let flac_before = inspect_file(&flac, &registry).expect("inspect FLAC");
    assert!(flac_before
        .entries
        .iter()
        .any(|entry| entry.key.starts_with("Vorbis:")));
    let flac_clean = clean_file(
        &flac,
        tmp.path(),
        &registry,
        &clean_opts(&tmp.path().join("flac-clean"), &[]),
    )
    .expect("clean FLAC");
    assert!(inspect_file(&flac_clean.output_path, &registry)
        .expect("inspect cleaned FLAC")
        .entries
        .is_empty());
    let _ = TagType::VorbisComments;

    let wav = tmp.path().join("dirty.wav");
    synthetic_wav(&wav);
    let wav_before = inspect_file(&wav, &registry).expect("inspect WAV");
    assert!(
        wav_before
            .entries
            .iter()
            .any(|entry| entry.key.starts_with("RIFF:")),
        "{:?}",
        wav_before.entries
    );
    let wav_clean = clean_file(
        &wav,
        tmp.path(),
        &registry,
        &clean_opts(&tmp.path().join("wav-clean"), &[]),
    )
    .expect("clean WAV");
    assert!(inspect_file(&wav_clean.output_path, &registry)
        .expect("inspect cleaned WAV")
        .entries
        .is_empty());
}

fn synthetic_video(brand: &[u8; 4]) -> Vec<u8> {
    let mut ftyp_payload = brand.to_vec();
    ftyp_payload.extend_from_slice(&0u32.to_be_bytes());
    ftyp_payload.extend_from_slice(brand);
    let ftyp = mp4_box(b"ftyp", &ftyp_payload);
    let mut mvhd_body = vec![0; 4];
    mvhd_body.extend_from_slice(&100u32.to_be_bytes());
    mvhd_body.extend_from_slice(&200u32.to_be_bytes());
    mvhd_body.extend_from_slice(&1000u32.to_be_bytes());
    mvhd_body.extend_from_slice(&0u32.to_be_bytes());
    mvhd_body.extend_from_slice(&[0; 80]);
    let mvhd = mp4_box(b"mvhd", &mvhd_body);
    let mut xyz_payload = vec![0; 8];
    xyz_payload.extend_from_slice(b"+41.0082+028.9784/");
    let xyz = mp4_box(b"\xa9xyz", &xyz_payload);
    let mut too_payload = vec![0; 8];
    too_payload.extend_from_slice(b"Synthetic Encoder\0");
    let too = mp4_box(b"\xa9too", &too_payload);
    let mut udta_payload = xyz;
    udta_payload.extend(too);
    let udta = mp4_box(b"udta", &udta_payload);
    let mut stco_payload = vec![0; 4];
    stco_payload.extend_from_slice(&1u32.to_be_bytes());
    stco_payload.extend_from_slice(&0u32.to_be_bytes());
    let stco = mp4_box(b"stco", &stco_payload);
    let stbl = mp4_box(b"stbl", &stco);
    let minf = mp4_box(b"minf", &stbl);
    let mdia = mp4_box(b"mdia", &minf);
    let trak = mp4_box(b"trak", &mdia);
    let mut moov_payload = mvhd;
    moov_payload.extend(trak);
    moov_payload.extend(udta);
    let moov = mp4_box(b"moov", &moov_payload);
    let mut uuid_payload = vec![
        0xbe, 0x7a, 0xcf, 0xcb, 0x97, 0xa9, 0x42, 0xe8, 0x9c, 0x71, 0x99, 0x94, 0x91, 0xe3, 0xaf,
        0xac,
    ];
    uuid_payload.extend_from_slice(b"<x:xmpmeta>SENSITIVE_XMP</x:xmpmeta>");
    let uuid = mp4_box(b"uuid", &uuid_payload);
    let payload = b"VIDEO_FRAME_DATA";
    let mdat = mp4_box(b"mdat", payload);
    let mdat_offset = ftyp.len() + moov.len() + uuid.len() + 8;
    let mut data = ftyp;
    let moov_start = data.len();
    data.extend(moov);
    // stco is the only four byte zero placeholder in this constructed moov at the end of stco.
    let marker = data
        .windows(4)
        .position(|window| window == b"stco")
        .expect("stco marker");
    data[marker + 12..marker + 16].copy_from_slice(&(mdat_offset as u32).to_be_bytes());
    let _ = moov_start;
    data.extend(uuid);
    data.extend(mdat);
    data
}

fn stco_offset(data: &[u8]) -> u32 {
    let marker = data
        .windows(4)
        .position(|window| window == b"stco")
        .expect("stco marker");
    u32::from_be_bytes(
        data[marker + 12..marker + 16]
            .try_into()
            .expect("stco offset"),
    )
}

#[test]
fn test_video_mp4_mov_clean_and_stco_integrity() {
    let tmp = TempDir::new().expect("tempdir");
    let registry = HandlerRegistry::with_default_handlers();
    let mp4 = tmp.path().join("video.mp4");
    fs::write(&mp4, synthetic_video(b"isom")).expect("write MP4");
    let before = inspect_file(&mp4, &registry).expect("inspect MP4");
    assert_eq!(before.format, FormatKind::Mp4);
    for key in [
        "MP4:GPS:xyz",
        "MP4:udta:�too",
        "MP4:mvhd:creation_time",
        "MP4:mvhd:modification_time",
        "MP4:XMP",
    ] {
        assert!(
            before.entries.iter().any(|entry| entry.key == key),
            "missing {key}: {:?}",
            before.entries
        );
    }
    let source_bytes = fs::read(&mp4).unwrap();
    let original_offset = stco_offset(&source_bytes) as usize;
    assert_eq!(
        &source_bytes[original_offset..original_offset + 16],
        b"VIDEO_FRAME_DATA"
    );
    let cleaned = clean_file(
        &mp4,
        tmp.path(),
        &registry,
        &clean_opts(&tmp.path().join("mp4-clean"), &[]),
    )
    .expect("clean MP4");
    let after_bytes = fs::read(&cleaned.output_path).unwrap();
    assert!(inspect_file(&cleaned.output_path, &registry)
        .expect("inspect cleaned MP4")
        .entries
        .is_empty());
    let cleaned_offset = stco_offset(&after_bytes) as usize;
    assert_eq!(
        cleaned_offset,
        original_offset - (source_bytes.len() - after_bytes.len()),
        "original={original_offset} cleaned={cleaned_offset} source={} output={}",
        source_bytes.len(),
        after_bytes.len()
    );
    assert_eq!(
        &after_bytes[cleaned_offset..cleaned_offset + 16],
        b"VIDEO_FRAME_DATA"
    );

    let mov = tmp.path().join("video.mov");
    fs::write(&mov, synthetic_video(b"qt  ")).expect("write MOV");
    let mov_before = inspect_file(&mov, &registry).expect("inspect MOV");
    assert_eq!(mov_before.format, FormatKind::Mov);
    let mov_clean = clean_file(
        &mov,
        tmp.path(),
        &registry,
        &clean_opts(&tmp.path().join("mov-clean"), &["MP4:udta:�too"]),
    )
    .expect("selectively clean MOV");
    let mov_after = inspect_file(&mov_clean.output_path, &registry).expect("inspect selective MOV");
    assert_eq!(
        mov_after
            .entries
            .iter()
            .map(|entry| entry.key.as_str())
            .collect::<Vec<_>>(),
        ["MP4:udta:�too"]
    );
}

#[test]
fn test_svg_clean_and_selective_keep() {
    let tmp = TempDir::new().expect("tempdir");
    let registry = HandlerRegistry::with_default_handlers();
    let input = tmp.path().join("dirty.svg");
    fs::write(&input, r#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" xmlns:rdf="urn:rdf" xmlns:cc="urn:cc" xmlns:dc="urn:dc" xmlns:inkscape="urn:inkscape" xmlns:sodipodi="urn:sodipodi" inkscape:version="1.3" sodipodi:docname="secret.svg"><metadata><rdf:RDF><cc:Work><dc:creator>Alice</dc:creator><dc:title>Logo</dc:title></cc:Work></rdf:RDF></metadata><sodipodi:namedview id="base"/><!-- private note --><rect width="100" height="100" fill="red"/></svg>"#).expect("write SVG");
    let before = inspect_file(&input, &registry).expect("inspect SVG");
    for key in [
        "SVG:dc:creator",
        "SVG:dc:title",
        "SVG:sodipodi:namedview",
        "SVG:attr:inkscape:version",
        "SVG:attr:sodipodi:docname",
        "SVG:Comment",
    ] {
        assert!(
            before.entries.iter().any(|entry| entry.key == key),
            "missing {key}: {:?}",
            before.entries
        );
    }
    let clean = clean_file(
        &input,
        tmp.path(),
        &registry,
        &clean_opts(&tmp.path().join("svg-clean"), &[]),
    )
    .expect("clean SVG");
    let clean_text = fs::read_to_string(&clean.output_path).unwrap();
    assert!(clean_text.contains("<rect") && clean_text.contains("fill=\"red\""));
    assert!(
        !clean_text.contains("private note")
            && !clean_text.contains("sodipodi:")
            && !clean_text.contains("inkscape:")
            && !clean_text.contains("<metadata")
    );
    assert!(inspect_file(&clean.output_path, &registry)
        .expect("inspect cleaned SVG")
        .entries
        .is_empty());

    let selective = clean_file(
        &input,
        tmp.path(),
        &registry,
        &clean_opts(
            &tmp.path().join("svg-selective"),
            &["SVG:Comment", "SVG:attr:inkscape:version"],
        ),
    )
    .expect("selectively clean SVG");
    let selective_text = fs::read_to_string(&selective.output_path).unwrap();
    assert!(
        selective_text.contains("private note")
            && selective_text.contains("inkscape:version=\"1.3\"")
    );
    assert!(!selective_text.contains("sodipodi:") && !selective_text.contains("<metadata"));
}

#[test]
fn test_heic_and_avif_clean_and_iloc_integrity() {
    let tmp = TempDir::new().expect("tempdir");
    let registry = HandlerRegistry::with_default_handlers();
    for (name, brand, format) in [
        ("test.heic", b"heic", FormatKind::Heic),
        ("test.avif", b"avif", FormatKind::Avif),
    ] {
        let input = tmp.path().join(name);
        fs::write(&input, heif_fixture(brand)).expect("write HEIF fixture");
        let before = inspect_file(&input, &registry).expect("inspect HEIF");
        assert_eq!(before.format, format);
        assert!(
            before.entries.iter().any(|entry| entry.key == "EXIF:Make"),
            "{:?}",
            before.entries
        );
        assert!(before.entries.iter().any(|entry| entry.key == "XMP:Packet"));
        let cleaned = clean_file(
            &input,
            tmp.path(),
            &registry,
            &clean_opts(&tmp.path().join(format!("{name}-clean")), &[]),
        )
        .expect("clean HEIF");
        let bytes = fs::read(&cleaned.output_path).unwrap();
        assert!(inspect_file(&cleaned.output_path, &registry)
            .expect("inspect cleaned HEIF")
            .entries
            .is_empty());
        assert!(!bytes
            .windows(b"SecretCam".len())
            .any(|window| window == b"SecretCam"));
        assert!(!bytes
            .windows(b"SENSITIVE_XMP_PACKET".len())
            .any(|window| window == b"SENSITIVE_XMP_PACKET"));
        let image_offset = heif_image_offset(&bytes);
        assert_eq!(
            &bytes[image_offset..image_offset + 18],
            b"IMAGE_PAYLOAD_1234"
        );

        let selective = clean_file(
            &input,
            tmp.path(),
            &registry,
            &clean_opts(
                &tmp.path().join(format!("{name}-selective")),
                &["XMP:Packet"],
            ),
        )
        .expect("selectively clean HEIF");
        let selective_bytes = fs::read(&selective.output_path).unwrap();
        let selective_entries =
            inspect_file(&selective.output_path, &registry).expect("inspect selective HEIF");
        assert!(selective_entries
            .entries
            .iter()
            .any(|entry| entry.key == "XMP:Packet"));
        assert!(!selective_entries
            .entries
            .iter()
            .any(|entry| entry.key.starts_with("EXIF:")));
        assert!(!selective_bytes
            .windows(b"SecretCam".len())
            .any(|window| window == b"SecretCam"));
    }
}

fn heif_image_offset(data: &[u8]) -> usize {
    let marker = data
        .windows(4)
        .position(|window| window == b"iloc")
        .expect("iloc marker");
    let count_pos = marker + 4 + 4 + 2;
    let count = u16::from_be_bytes(data[count_pos..count_pos + 2].try_into().unwrap());
    let mut cursor = count_pos + 2;
    for _ in 0..count {
        let id = u16::from_be_bytes(data[cursor..cursor + 2].try_into().unwrap());
        cursor += 2 + 2;
        let extents = u16::from_be_bytes(data[cursor..cursor + 2].try_into().unwrap());
        cursor += 2;
        let offset = u32::from_be_bytes(data[cursor..cursor + 4].try_into().unwrap()) as usize;
        cursor += 8;
        if id == 1 && extents == 1 {
            return offset;
        }
    }
    panic!("image iloc entry missing")
}
