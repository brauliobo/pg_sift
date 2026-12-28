pub use crate::abi::consts::{SIFT_COL_MAX_LANES, SIFT_COL_SHAPE_INET, SIFT_COL_SHAPE_RANGE};
pub use crate::abi::sift_types::SiftColDef;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE,
    SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTNULL, SIFT_COLD_ASTEXT, SIFT_COLD_DERIVED,
    SIFT_COLD_FOUND, SIFT_COLD_LOSSY, SIFT_COLD_NET, SIFT_COLD_NOIMAGE, SIFT_COLD_SCOPE,
    SIFT_COLD_SHAPE, SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT,
    SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLT_BYTEA, SIFT_COLT_DATE, SIFT_COLT_ENUM,
    SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8,
    SIFT_COLT_INTERVAL, SIFT_COLT_JSONB, SIFT_COLT_MACADDR, SIFT_COLT_MACADDR8, SIFT_COLT_MONEY,
    SIFT_COLT_NUMERIC, SIFT_COLT_OTHER, SIFT_COLT_TEXT, SIFT_COLT_TIME, SIFT_COLT_TIMESTAMP,
    SIFT_COLT_TIMESTAMPTZ, SIFT_COLT_TIMETZ, SIFT_COLT_UUID, SIFT_COLT_VARLENA, SIFT_COLTAG_NUMBER,
    SIFT_COLTAG_UNKNOWN,
};
pub const SIFT_COL_ARRLEN_LANES: usize = 3;
pub const SIFT_COL_ARR_NOIMAGE: c_int = 2;
pub const SIFT_COLW_NONE: c_int = 0;
pub const SIFT_COLW_NONNULL: c_int = 2;
pub const SIFT_COLW_SHAPE: c_int = 6;
pub use crate::abi::consts::SIFT_COL_SHAPE_PREDS;
const _: () = assert!(size_of::<SiftColDef>() == 40);
#[repr(C)]
#[derive(Clone, Copy)]
pub union SiftColValUnion {
    pub i: i64,
    pub f: f64,
    pub s: *const c_char,
}
impl core::fmt::Debug for SiftColValUnion {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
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
sift_pg_base::from_zeros!(SiftColValue);
const _: () = assert!(size_of::<SiftColValue>() == 48);
impl SiftColValue {
    #[inline]
    pub const fn zero() -> Self {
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
            ..Self::zero()
        }
    }
}
/// C-ABI `SiftColPred` (`src/col/api/source.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftColPred<Op = c_int> {
    pub col: c_int,
    pub op: Op,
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

// SAFETY: all fields accept all-zero bytes.
unsafe impl<T: sift_pg_base::zero::FromZeros> sift_pg_base::zero::FromZeros for SiftColPred<T> {}
