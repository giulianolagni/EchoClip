//! Core library for EchoClip, independent of Tauri and the UI.

pub mod capture;
pub mod db;
pub mod embeddings;
pub mod ocr;
pub mod privacy;

pub use capture::{
    classify_text, image_content_hash, is_clipboard_excluded_by_os, text_content_hash,
    ActiveWindowInfo, CaptureConfig, CaptureController, CaptureError, IngestOutcome,
    ScreenshotWatcher,
};
pub use db::{
    Database, DbError, InsertOutcome, Item, ItemKind, KindCounts, MatchKind, MemoryStats, NewItem,
    SearchFilters, SearchResult,
};
pub use embeddings::{
    EmbeddingError, EmbeddingMode, EmbeddingProvider, EmbeddingWorker, LocalNgramProvider,
    OllamaProvider, ProviderStatus,
};
pub use ocr::{compute_dhash, run_ocr, save_compressed_image, OcrError};
pub use privacy::{BlockReason, FirewallConfig, FirewallDecision, PrivacyFirewall};

/// Returns the version of the EchoClip core library.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_matches_workspace_version() {
        assert_eq!(version(), "0.1.0");
    }
}
