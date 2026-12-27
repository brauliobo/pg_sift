//! Granule-level compressed filter predicate compilation, dictionary/FSST
//! caches, and top-level dispatch (`src/col/granule/filter.c`).

/// Column physical storage domain (`SiftColStore`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ColStore {
    Int,
    F4,
    F8,
    Str,
}

/// Column definition metadata for predicate compilation (`SiftColDef`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ColDef {
    pub store: ColStore,
    pub parent: i32,
    pub lane: u8,
    pub wide: bool,
}

impl ColDef {
    #[inline]
    pub const fn simple(store: ColStore) -> Self {
        Self {
            store,
            parent: -1,
            lane: 0,
            wide: false,
        }
    }
}

/// Predicate operator (`SiftColOp`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ColOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    NotIn,
    IsNull,
    IsNotNull,
    KeyExists,
    Prefix,
    Suffix,
    Contains,
    NotContains,
    IContains,
    Like,
    ILike,
    IEq,
    IIn,
}

/// Typed predicate literal (`SiftColValue`).
#[derive(Clone, Debug, PartialEq)]
pub enum PredVal {
    Int(i64),
    Float(f64),
    Str(Vec<u8>),
}

impl PredVal {
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::Int(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Str(b) => Some(b.as_slice()),
            _ => None,
        }
    }
}

/// Column predicate (`SiftColPred`).
#[derive(Clone, Debug, PartialEq)]
pub struct ColPred {
    pub col: usize,
    pub op: ColOp,
    pub vals: Vec<PredVal>,
    pub utf8_ic: bool,
}

impl ColPred {
    pub fn is_null(col: usize) -> Self {
        Self {
            col,
            op: ColOp::IsNull,
            vals: Vec::new(),
            utf8_ic: false,
        }
    }
}
