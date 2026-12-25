//! Shared C-ABI struct definitions for root `src/col/` FFI modules.
//! Layout parity with `src/col/api/leaf.h` and `src/col/api/source.h` is asserted at compile time.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub use sift_abi::col::SIFT_COLD_ASTEXT;
pub use sift_abi::col::SIFT_COLD_DERIVED;
pub use sift_abi::col::SIFT_COLD_FOUND;
pub use sift_abi::col::SIFT_COLD_LOSSY;
pub use sift_abi::col::SIFT_COLD_NET;
pub use sift_abi::col::SIFT_COLD_NOIMAGE;
pub use sift_abi::col::SIFT_COLD_SCOPE;
pub use sift_abi::col::SIFT_COLD_SHAPE;
pub use sift_abi::col::SIFT_COLK_GROUP;
pub use sift_abi::col::SIFT_COLK_SCALAR;
pub use sift_abi::col::SIFT_COLOP_EQ;
pub use sift_abi::col::SIFT_COLOP_GE;
pub use sift_abi::col::SIFT_COLOP_GT;
pub use sift_abi::col::SIFT_COLOP_IN;
pub use sift_abi::col::SIFT_COLOP_LE;
pub use sift_abi::col::SIFT_COLOP_LT;
pub use sift_abi::col::SIFT_COLOP_NE;
pub use sift_abi::col::SIFT_COLOP_NOTNULL;
pub use sift_abi::col::SIFT_COLS_F4;
pub use sift_abi::col::SIFT_COLS_F8;
pub use sift_abi::col::SIFT_COLS_INT;
pub use sift_abi::col::SIFT_COLS_STR;
pub use sift_abi::col::SIFT_COLT_BOOL;
pub use sift_abi::col::SIFT_COLT_BYTEA;
pub use sift_abi::col::SIFT_COLT_DATE;
pub use sift_abi::col::SIFT_COLT_ENUM;
pub use sift_abi::col::SIFT_COLT_FLOAT4;
pub use sift_abi::col::SIFT_COLT_FLOAT8;
pub use sift_abi::col::SIFT_COLT_INT2;
pub use sift_abi::col::SIFT_COLT_INT4;
pub use sift_abi::col::SIFT_COLT_INT8;
pub use sift_abi::col::SIFT_COLT_INTERVAL;
pub use sift_abi::col::SIFT_COLT_JSONB;
pub use sift_abi::col::SIFT_COLT_MACADDR;
pub use sift_abi::col::SIFT_COLT_MACADDR8;
pub use sift_abi::col::SIFT_COLT_MONEY;
pub use sift_abi::col::SIFT_COLT_NUMERIC;
pub use sift_abi::col::SIFT_COLT_OTHER;
pub use sift_abi::col::SIFT_COLT_TEXT;
pub use sift_abi::col::SIFT_COLT_TIME;
pub use sift_abi::col::SIFT_COLT_TIMESTAMP;
pub use sift_abi::col::SIFT_COLT_TIMESTAMPTZ;
pub use sift_abi::col::SIFT_COLT_TIMETZ;
pub use sift_abi::col::SIFT_COLT_UUID;
pub use sift_abi::col::SIFT_COLT_VARLENA;
pub use sift_abi::col::SIFT_COLTAG_NUMBER;
pub use sift_abi::col::SIFT_COLTAG_UNKNOWN;

pub const SIFT_COL_SHAPE_RANGE: c_int = 1;
pub const SIFT_COL_SHAPE_INET: c_int = 2;
pub const SIFT_COL_MAX_LANES: usize = 3;
pub const SIFT_COL_ARRLEN_LANES: usize = 3;
pub const SIFT_COL_ARR_NOIMAGE: c_int = 2;

pub const SIFT_COLW_NONE: c_int = 0;
pub const SIFT_COLW_NONNULL: c_int = 2;
pub const SIFT_COLW_SHAPE: c_int = 6;

pub const SIFT_COL_SHAPE_PREDS: usize = 4;

/// C-ABI `SiftColDef` (`src/col/api/leaf.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftColDef {
    pub id: i16,
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub flags: u16,
    pub attno: i16,
    pub col_type: u8,
    pub path: *const c_char,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    pub name: *const c_char,
}

const _: () = assert!(size_of::<SiftColDef>() == 40);

/// Payload union of `SiftColValue`.
#[repr(C)]
#[derive(Clone, Copy)]
pub union SiftColValUnion {
    pub i: i64,
    pub f: f64,
    pub s: *const c_char,
}

impl core::fmt::Debug for SiftColValUnion {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // SAFETY: reading `i` as raw 64-bit representation is always valid for this union.
        write!(f, "SiftColValUnion({:#x})", unsafe { self.i })
    }
}

/// C-ABI `SiftColValue` (`src/col/api/leaf.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftColValue {
    pub v: SiftColValUnion,
    pub len: u32,
    pub lo: i64,
    pub isnull: bool,
    pub overflow: bool,
    pub xp: *const c_char,
    pub xplen: u32,
    pub tag: u8,
}

const _: () = assert!(size_of::<SiftColValue>() == 48);

impl SiftColValue {
    #[inline]
    pub const fn zeroed() -> Self {
        Self {
            v: SiftColValUnion { i: 0 },
            len: 0,
            lo: 0,
            isnull: false,
            overflow: false,
            xp: ptr::null(),
            xplen: 0,
            tag: 0,
        }
    }

    #[inline]
    pub const fn from_i64(val: i64) -> Self {
        Self {
            v: SiftColValUnion { i: val },
            ..Self::zeroed()
        }
    }
}

/// C-ABI `SiftColPred` (`src/col/api/source.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftColPred {
    pub col: c_int,
    pub op: c_int,
    pub nvals: c_int,
    pub vals: *const SiftColValue,
    pub collid: u32,
    pub exc_pass: bool,
}

const _: () = assert!(size_of::<SiftColPred>() == 32);

/// C-ABI `SiftColSel` (`src/col/api/source.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftColSel {
    pub n: u32,
    pub nwords: u32,
    pub count: u32,
    pub bits: *mut u64,
}

/// C-ABI `SiftColVec` (`src/col/api/source.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftColVec {
    pub store: c_int,
    pub n: u32,
    pub i: *const i64,
    pub f: *const f64,
    pub codes: *const u32,
    pub dict: *const c_void,
    pub voff: *const u64,
    pub vbytes: *const c_char,
    pub nulls: *const u64,
    pub ovf: *const u64,
    pub offsets: *const u32,
    pub nrows: u32,
}

/// C-ABI `SiftColWTest` (`src/col/api/source.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftColWTest {
    pub verdict: c_int,
    pub pred: SiftColPred,
    pub nan_passes: bool,
    pub shape: *mut c_void,
}

const _: () = assert!(size_of::<SiftColWTest>() == 56);

/// C-ABI `ItemPointerData` (6 bytes, 2-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ItemPointerData {
    pub blk_hi: u16,
    pub blk_lo: u16,
    pub off: u16,
}

/// C-ABI `SiftColRow` (`src/col/api/leaf.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftColRow {
    pub tid: ItemPointerData,
    pub ncols: c_int,
    pub val: *mut SiftColValue,
    pub elem: *mut *mut SiftColValue,
}

/// C-ABI `Interval` (`datatype/timestamp.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PgInterval {
    pub time: i64,
    pub day: i32,
    pub month: i32,
}

#[inline]
pub fn def_shape(d: &SiftColDef) -> c_int {
    if d.lane != 0 || d.col_type != SIFT_COLT_VARLENA || (d.flags & SIFT_COLD_SHAPE) == 0 {
        return 0;
    }
    if (d.flags & SIFT_COLD_NET) != 0 {
        SIFT_COL_SHAPE_INET
    } else if d.lanes == 3 {
        SIFT_COL_SHAPE_RANGE
    } else {
        0
    }
}

#[inline]
pub fn def_is_image(d: &SiftColDef) -> bool {
    d.col_type == SIFT_COLT_VARLENA
        || d.col_type == SIFT_COLT_MACADDR
        || d.col_type == SIFT_COLT_MACADDR8
        || d.col_type == SIFT_COLT_TIMETZ
        || (d.store == SIFT_COLS_STR
            && (d.col_type == SIFT_COLT_UUID || d.col_type == SIFT_COLT_BYTEA))
}

#[inline]
pub fn def_arrlen_head(d: &SiftColDef) -> bool {
    d.col_type == SIFT_COLT_VARLENA
        && (d.lanes as usize) == SIFT_COL_ARRLEN_LANES
        && (d.flags & SIFT_COLD_SHAPE) == 0
}

#[inline]
pub fn def_arrlen_lane(d: &SiftColDef) -> bool {
    d.col_type == SIFT_COLT_VARLENA && d.lane > 0 && (d.flags & SIFT_COLD_SHAPE) == 0
}
