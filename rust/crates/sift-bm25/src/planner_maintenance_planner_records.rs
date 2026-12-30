//! Pure-Rust data records and constants extracted from `sift-pg-bm25` (`#![forbid(unsafe_code)]`).

#[derive(Debug, Default)]
pub struct Strategy {
    pub valid: bool,
    pub negated: bool,
    pub strategy: i64,
}

#[derive(Debug, Default)]
pub struct EstimateSrc {
    pub valid: bool,
    pub terms: f64,
    pub range_terms: f64,
    pub postings: f64,
    pub random_cost: f64,
    pub seq_cost: u64,
    pub docs: u64,
}

#[derive(Debug)]
pub struct CorpusStats {
    pub valid: bool,
    pub docs: u64,
    pub length: u64,
    pub bytes: u64,
}
