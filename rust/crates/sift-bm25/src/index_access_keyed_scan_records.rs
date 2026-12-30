//! Pure-Rust data records and constants extracted from `sift-pg-bm25` (`#![forbid(unsafe_code)]`).

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum KeyedScanOp {
    InitRound = 0,
    EvalCandKeys = 1,
    Compare = 2,
    Keep = 3,
    Release = 4,
    TiePut = 5,
    TieDrop = 6,
    TieFinish = 7,
    TieNext = 8,
    FilterPage = 9,
    RankBegin = 10,
    RankNext = 11,
    ScoredTiePut = 12,
    RankEnd = 13,
    EndCollect = 14,
    VisibleCheck = 15,
    KtieNext = 16,
    KtieEnd = 17,
}

#[derive(Debug)]
pub struct KeyedState<E> {
    pub krows: Vec<E>,
    pub kpos: usize,
    pub knties: u64,
    pub kheld: i64,
    pub kpasses: i64,
    pub kcomplete: bool,
    pub ktie_ready: bool,
    pub ktie_key: u64,
    pub ktie_score: f32,
    pub has_kties: bool,
}

impl<E> Default for KeyedState<E> {
    fn default() -> Self {
        Self {
            krows: Vec::new(),
            kpos: 0,
            knties: 0,
            kheld: 0,
            kpasses: 0,
            kcomplete: false,
            ktie_ready: false,
            ktie_key: 0,
            ktie_score: 0.0,
            has_kties: false,
        }
    }
}
