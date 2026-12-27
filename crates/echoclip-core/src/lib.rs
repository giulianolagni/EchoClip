//! Core library for EchoClip, independent of Tauri and the UI.

pub mod db;
pub mod privacy;

pub use db::{
    Database, DbError, InsertOutcome, Item, ItemKind, KindCounts, MatchKind, MemoryStats, NewItem,
    SearchFilters, SearchResult,
};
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
