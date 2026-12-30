use crate::core::handler::MetadataHandler;
use crate::core::model::{
    classify_risk, CleanOptions, CleanReport, CoreError, FormatKind, MetadataEntry, RiskLevel,
};
use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFile, TaggedFileExt};
use lofty::picture::PictureType;
use lofty::tag::{TagExt, TagType};
use std::fs;
use std::path::Path;
use tempfile::Builder;

pub struct AudioHandler;

const TAG_TYPES: [TagType; 7] = [
    TagType::Id3v2,
    TagType::Id3v1,
    TagType::VorbisComments,
    TagType::Ape,
    TagType::Mp4Ilst,
    TagType::RiffInfo,
    TagType::AiffText,
];

impl MetadataHandler for AudioHandler {
    fn detect(&self, path: &Path, header: &[u8]) -> Option<FormatKind> {
        if header.starts_with(b"fLaC") {
            return Some(FormatKind::Flac);
        }
        if header.starts_with(b"OggS") {
            return Some(FormatKind::Ogg);
        }
        if header.len() >= 12 && &header[0..4] == b"RIFF" && &header[8..12] == b"WAVE" {
            return Some(FormatKind::Wav);
        }

        let is_ftyp = header.len() >= 12 && &header[4..8] == b"ftyp";
        if is_ftyp {
            let brand = &header[8..12];
            let extension_is_m4a = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("m4a"));
            let known_audio_brand = matches!(brand, b"M4A " | b"M4B " | b"M4P ");
            let excluded_brand = matches!(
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
                    | b"M4V "
                    | b"qt  "
                    | b"heic"
                    | b"heix"
                    | b"hevc"
                    | b"hevx"
                    | b"mif1"
                    | b"msf1"
                    | b"avif"
                    | b"avis"
            );
            if known_audio_brand || (extension_is_m4a && !excluded_brand) {
                return Some(FormatKind::M4a);
            }
        }

        let is_mp3 = header.starts_with(b"ID3")
            || infer::get(header)
                .map(|kind| kind.mime_type() == "audio/mpeg")
                .unwrap_or(false)
            || (path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("mp3"))
                && header.len() >= 2
                && header[0] == 0xFF
                && (header[1] & 0xE0) == 0xE0);
        is_mp3.then_some(FormatKind::Mp3)
    }

    fn inspect(
        &self,
        path: &Path,
        _format: FormatKind,
    ) -> Result<(Vec<MetadataEntry>, Vec<String>), CoreError> {
        let tagged_file = read_audio(path, "inspect")?;
        Ok((collect_entries(&tagged_file), Vec::new()))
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

        let parent = output
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        // Lofty uses the extension as part of format detection for formats whose
        // audio payload is too small or unusual to identify from its header.
        let suffix = input
            .extension()
            .map(|extension| format!(".{}", extension.to_string_lossy()))
            .unwrap_or_default();
        let temp = Builder::new().suffix(&suffix).tempfile_in(parent)?;
        fs::copy(input, temp.path())?;

        let mut tagged_file = read_audio(temp.path(), "clean")?;
        let existing_tag_types: Vec<TagType> = tagged_file
            .tags()
            .iter()
            .map(|tag| tag.tag_type())
            .collect();
        if opts.keep_keys.is_empty() {
            tagged_file.clear();
        } else {
            for tag_type in TAG_TYPES {
                let should_remove = if let Some(tag) = tagged_file.tag_mut(tag_type) {
                    let prefix = tag_prefix(tag_type);
                    tag.retain(|item| {
                        let key = format!("{prefix}:{:?}", item.key());
                        opts.should_keep(&key)
                    });

                    let pictures_to_remove: Vec<PictureType> = tag
                        .pictures()
                        .iter()
                        .filter_map(|picture| {
                            let key = format!("{prefix}:Picture:{:?}", picture.pic_type());
                            (!opts.should_keep(&key)).then_some(picture.pic_type())
                        })
                        .collect();
                    for picture_type in pictures_to_remove {
                        tag.remove_picture_type(picture_type);
                    }
                    tag.is_empty()
                } else {
                    false
                };
                if should_remove {
                    tagged_file.remove(tag_type);
                }
            }
        }

        // Writers replace existing tags but do not consistently remove a tag
        // when its in-memory representation has been cleared. Remove each
        // original tag from the copied file first, then write retained tags.
        let retained_tags = tagged_file.tags().to_vec();
        tagged_file.clear();
        for tag_type in existing_tag_types {
            tag_type.remove_from_path(temp.path()).map_err(|error| {
                CoreError::CleanError(format!("Failed to remove audio tag: {error}"))
            })?;
        }
        for tag in retained_tags {
            tagged_file.insert_tag(tag);
        }

        tagged_file
            .save_to_path(temp.path(), WriteOptions::default())
            .map_err(|error| {
                CoreError::CleanError(format!("Failed to write audio tags: {error}"))
            })?;
        temp.as_file().sync_all()?;
        if let Ok(metadata) = fs::metadata(input) {
            fs::set_permissions(temp.path(), metadata.permissions())?;
        }
        temp.persist(output)
            .map_err(|error| CoreError::Io(error.error))?;

        let (remaining_entries, _) = self.inspect(output, format)?;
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

fn read_audio(path: &Path, action: &str) -> Result<TaggedFile, CoreError> {
    lofty::read_from_path(path).map_err(|error| {
        let error_text = format!("Failed to {action} audio metadata: {error}");
        if action == "inspect" {
            CoreError::ParseError(error_text)
        } else {
            CoreError::CleanError(error_text)
        }
    })
}

fn collect_entries(tagged_file: &TaggedFile) -> Vec<MetadataEntry> {
    let mut entries = Vec::new();
    for tag in tagged_file.tags() {
        let prefix = tag_prefix(tag.tag_type());
        for item in tag.items() {
            let key = format!("{prefix}:{:?}", item.key());
            let value = match item.value() {
                lofty::tag::ItemValue::Text(text) | lofty::tag::ItemValue::Locator(text) => {
                    truncate_text(text)
                }
                lofty::tag::ItemValue::Binary(bytes) => format!("Binary ({} bytes)", bytes.len()),
            };
            entries.push(MetadataEntry::new(
                key.clone(),
                value,
                format!("Audio Tag ({prefix})"),
                classify_risk(&key),
                true,
            ));
        }
        for picture in tag.pictures() {
            let key = format!("{prefix}:Picture:{:?}", picture.pic_type());
            let mime = picture
                .mime_type()
                .map(ToString::to_string)
                .unwrap_or_else(|| "unknown MIME type".to_string());
            entries.push(MetadataEntry::new(
                key,
                format!("{mime}, {} bytes", picture.data().len()),
                "Embedded Artwork",
                RiskLevel::High,
                true,
            ));
        }
    }
    entries
}

fn tag_prefix(tag_type: TagType) -> &'static str {
    match tag_type {
        TagType::Id3v2 => "ID3v2",
        TagType::Id3v1 => "ID3v1",
        TagType::VorbisComments => "Vorbis",
        TagType::Ape => "APE",
        TagType::Mp4Ilst => "MP4",
        TagType::RiffInfo => "RIFF",
        TagType::AiffText => "AIFF",
        _ => "Audio",
    }
}

fn truncate_text(text: &str) -> String {
    const MAX_CHARS: usize = 256;
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}
