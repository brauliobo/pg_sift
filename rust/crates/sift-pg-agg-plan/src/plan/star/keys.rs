use super::super::abi::star::{SIFT_STAR_MAX_KEYS, SSC_STR, star_hash_bytes64, star_mix64};
use core::mem::MaybeUninit;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_base::guard::opt_slice;

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Key<'a> {
    Number(i64),
    Text(usize, &'a [u8]),
}

impl Key<'_> {
    pub(super) fn hash(&self) -> u64 {
        match self {
            Self::Number(value) => star_mix64(*value as u64),
            Self::Text(_, bytes) => star_hash_bytes64(bytes),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Column<'a> {
    values: &'a [u64],
    nulls: &'a [u8],
    lengths: Option<&'a [u32]>,
    arena: &'a [MaybeUninit<u8>],
}

impl<'a> Column<'a> {
    pub(super) unsafe fn borrow(d: &'a CSiftStarDim, k: usize) -> Self {
        let n = d.nrows as usize;
        unsafe {
            Self {
                values: opt_slice(d.col[k], n),
                nulls: opt_slice(d.null[k], n),
                lengths: (d.shape.kcls[k] == SSC_STR).then(|| opt_slice(d.len[k], n)),
                arena: opt_slice(d.arena.cast(), d.arena_used as usize),
            }
        }
    }

    pub(super) fn is_null(&self, row: u32) -> bool {
        self.nulls[row as usize] != 0
    }

    pub(super) fn value(&self, row: u32) -> i64 {
        self.values[row as usize] as i64
    }

    pub(super) fn key(&self, row: u32) -> Key<'a> {
        let Some(lengths) = self.lengths else {
            return Key::Number(self.value(row));
        };
        let len = lengths[row as usize] as usize;
        if len == 0 {
            return Key::Text(0, &[]);
        }
        let offset = self.values[row as usize] as usize;
        let bytes = &self.arena[offset..][..len];
        // SAFETY: each stored offset and length names initialized string bytes, excluding arena padding.
        Key::Text(len, unsafe { opt_slice(bytes.as_ptr().cast(), len) })
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Keys<'a> {
    pub(super) columns: [Column<'a>; SIFT_STAR_MAX_KEYS],
    pub(super) heads: &'a [u32],
    pub(super) ndistinct: u32,
    pub(super) nkeys: usize,
    pub(super) dense: bool,
    base: i64,
    capacity: u32,
    bitmap: &'a [u64],
}

impl<'a> Keys<'a> {
    pub(super) unsafe fn borrow(d: &'a CSiftStarDim) -> Self {
        let nkeys = d.shape.nkeys as usize;
        let mut keys = Self {
            ndistinct: d.ndistinct,
            nkeys,
            dense: d.dense,
            ..Self::default()
        };
        unsafe {
            if d.dense {
                keys.base = d.dbase;
                keys.capacity = d.dcap;
                keys.bitmap = opt_slice(d.dhas, d.dcap.div_ceil(64) as usize);
            } else {
                keys.heads = opt_slice(d.head, d.ht_cap as usize);
                for (k, col) in keys.columns[..nkeys].iter_mut().enumerate() {
                    *col = Column::borrow(d, k);
                }
            }
        }
        keys
    }

    pub(super) fn contains_dense(&self, key: i64) -> bool {
        let slot = key.wrapping_sub(self.base) as u64;
        slot < u64::from(self.capacity)
            && self.bitmap[(slot >> 6) as usize] & (1 << (slot & 63)) != 0
    }
}
