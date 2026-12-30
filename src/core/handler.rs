use crate::core::model::{CleanOptions, CleanReport, CoreError, FormatKind, MetadataEntry};
use std::path::Path;

pub trait MetadataHandler: Send + Sync {
    fn detect(&self, path: &Path, header: &[u8]) -> Option<FormatKind>;
    fn inspect(
        &self,
        path: &Path,
        format: FormatKind,
    ) -> Result<(Vec<MetadataEntry>, Vec<String>), CoreError>;
    fn clean(
        &self,
        input: &Path,
        output: &Path,
        format: FormatKind,
        opts: &CleanOptions,
    ) -> Result<CleanReport, CoreError>;
}

pub struct HandlerRegistry {
    handlers: Vec<Box<dyn MetadataHandler>>,
}

impl HandlerRegistry {
    pub fn new(handlers: Vec<Box<dyn MetadataHandler>>) -> Self {
        Self { handlers }
    }

    pub fn with_default_handlers() -> Self {
        Self::new(vec![
            Box::new(crate::handlers::image::ImageHandler),
            Box::new(crate::handlers::heif::HeifHandler),
            Box::new(crate::handlers::audio::AudioHandler),
            Box::new(crate::handlers::video::VideoHandler),
            Box::new(crate::handlers::svg::SvgHandler),
            Box::new(crate::handlers::pdf::PdfHandler),
            Box::new(crate::handlers::office::OfficeHandler),
        ])
    }

    pub fn find_handler(
        &self,
        path: &Path,
        header: &[u8],
    ) -> Option<(&dyn MetadataHandler, FormatKind)> {
        for handler in &self.handlers {
            if let Some(kind) = handler.detect(path, header) {
                return Some((handler.as_ref(), kind));
            }
        }
        None
    }
}
