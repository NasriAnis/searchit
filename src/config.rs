use std::path::PathBuf;

pub const SERVING_IP_PORT: &str = "127.0.0.1:8000";
pub const TOP_RESULTS: usize = 10;

// --- ranking (see search.rs) ---
/// Term-frequency saturation. Higher = repeated words count for more.
pub const BM25_K1: f64 = 1.2;
/// Length normalisation, 0 = none, 1 = full.
pub const BM25_B: f64 = 0.75;
/// Query words at least this long also match longer words starting with them.
pub const PREFIX_MIN_LEN: usize = 4;
/// ...but only words at most this many characters longer.
pub const PREFIX_MAX_EXTRA_CHARS: usize = 3;
/// A prefix match counts this much compared to an exact match.
pub const PREFIX_MATCH_WEIGHT: f64 = 0.7;
/// How many top pages get re-ranked for phrases / proximity.
pub const CANDIDATES_FOR_RERANK: usize = 200;
/// Same, for section/chapter search (each unit spans several pages).
pub const UNIT_CANDIDATES_FOR_RERANK: usize = 60;
/// Best-matching pages of a section/chapter looked at when re-ranking it.
pub const PAGES_PER_UNIT_FOR_RERANK: usize = 5;
/// Score multiplier when query words appear next to each other, in order:
/// x(1 + weight) when every consecutive pair is found.
pub const PROXIMITY_WEIGHT: f64 = 1.0;
/// Score multiplier for pages that look like a table of contents.
pub const TOC_PENALTY: f64 = 0.3;
/// Words shown in a result snippet.
pub const SNIPPET_TOKENS: usize = 30;

/// Where the index lives. Override with the SEARCHIT_DB environment variable,
/// otherwise `$XDG_DATA_HOME/searchit/index.bin` (`~/.local/share/...`).
pub fn index_path() -> PathBuf {
    if let Some(p) = std::env::var_os("SEARCHIT_DB") {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("searchit").join("index.bin")
}

/// Number of parsing threads: one per CPU core.
pub fn workers() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
}
