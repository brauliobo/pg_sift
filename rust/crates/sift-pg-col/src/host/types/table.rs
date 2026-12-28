use crate::abi::sift_types::SiftColDef;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_col_api::format::SIFT_COL_DICT_MAX_ENTRY;
use sift_f1_store::f1_preagg::SIFT_PAGG_MAX_MEAS;
#[cfg(feature = "host-pg")]
use sift_shm::RelFileLocator;
#[cfg(feature = "host-pg")]
/// C-ABI layout matching `SiftKeyOrderItem` (`src/col/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyOrderItem {
    pub name: *mut c_char,
    pub flags: u8,
}
/// C-ABI mirror of `SiftColSchema` in `src/col/api/predicate.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColSchema {
    pub ncols: c_int,
    pub ngroups: c_int,
    pub contain: bool,
    pub wide: bool,
    pub kinds: bool,
    pub connected: bool,
    pub coded: bool,
    pub scoped: bool,
    pub cols: *mut SiftColDef,
    pub child_off: *mut i16,
    pub children: *mut i16,
    pub hash: u32,
}
/// C-ABI mirror of `SiftCDict` in `src/col/api/predicate.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCDictC {
    pub mcxt: *mut HostMemCtx,
    pub n: u32,
    pub cap: u32,
    pub off: *mut u32,
    pub bytes: *mut u8,
    pub nbytes: usize,
    pub bytescap: usize,
    pub slots: *mut u64,
    pub nslots: u32,
    pub finds: u32,
    pub tests: u32,
    pub orows: u64,
    pub sorted: *mut u32,
    pub built: Option<unsafe extern "C" fn(d: *mut SiftCDictC, arg: *mut c_void)>,
    pub built_arg: *mut c_void,
    pub blocked: bool,
    pub stored_order: bool,
    pub look: *const SiftCDictLookC,
    pub rows: *mut u32,
    pub hashed: bool,
    pub packperm: bool,
    pub leaf1: c_int,
    pub leaf: *const SiftColDef,
    pub scan: bool,
    pub lz4_blocks: bool,
    pub tsig: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct StringInfoDataC {
    pub data: *mut core::ffi::c_char,
    pub len: i32,
    pub maxlen: i32,
    pub cursor: i32,
}
sift_pg_base::from_zeros!(StringInfoDataC);
impl Default for StringInfoDataC {
    fn default() -> Self {
        Self {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
        }
    }
}
/// C-ABI mirror of `typedef __int128 sift_w128 __attribute__((aligned(8)))`.
///
/// Two 64-bit integer eightbytes match SysV x86_64/AArch64 register passing and
/// 8-byte alignment in structs/pointers without triggering `improper_ctypes`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftW128C {
    pub lo: u64,
    pub hi: i64,
}
impl SiftW128C {
    #[inline]
    pub fn from_i128(v: i128) -> Self {
        Self {
            lo: v as u64,
            hi: (v >> 64) as i64,
        }
    }
    #[inline]
    pub fn to_i128(self) -> i128 {
        ((self.hi as i128) << 64) | i128::from(self.lo)
    }
}
/// C-ABI mirror of `SiftSegEntry` in `src/core/f1/page.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSegEntryC {
    pub r#gen: u64,
    pub kind: u8,
    pub format: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub reserved: u32,
    pub pad: u32,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub bytes: u64,
}
#[repr(C)]
#[cfg(feature = "host-pg")]
#[derive(Copy, Clone, Debug, Default)]
pub struct CJrnlCoversInfo {
    pub index_ready: bool,
    pub indisvalid: bool,
    pub indislive: bool,
    pub is_col_index: bool,
    pub is_partial: bool,
    pub jrnl_on: bool,
    pub format_major: u16,
    pub track_ctid: bool,
    pub key_not_null_validated: bool,
}
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CServingCandInfo {
    pub index_oid: u32,
    pub is_sift_col: bool,
    pub is_ready: bool,
    pub is_valid: bool,
    pub is_quarantined: bool,
    pub track_changes: *const c_char,
    pub tracks_key: bool,
    pub covers_key_col: bool,
    pub parent_track_deaf: bool,
    pub f2_jid_uninspected_ok: bool,
    pub f2_jid_inspected_ok: bool,
    pub in_service_major: u16,
    pub accepts_auto_key: bool,
}
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftConnParent {
    pub table: u32,
    pub index: u32,
    pub spec: *const CSiftConnSpec,
}
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftConnSpec {
    pub fk: *mut c_char,
    pub parent_schema: *mut c_char,
    pub parent_table: *mut c_char,
    pub parent_key: *mut c_char,
}
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftConnSpecs {
    pub n: c_int,
    pub automatic: bool,
    pub c: [*mut CSiftConnSpec; 8],
}
#[repr(C)]
#[cfg(feature = "host-pg")]
#[derive(Copy, Clone, Debug, Default)]
pub struct CParentKey {
    pub table: u32,
    pub att: i16,
}
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CVxidConflict {
    pub pid: c_int,
    pub proc_number: c_int,
    pub local_xid: u32,
}
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDefPair {
    pub name: *const c_char,
    pub val: *const c_char,
}
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `ColKeys` (`src/col/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColKeys {
    pub defs: *const SiftColDef,
    pub ndefs: c_int,
    pub first: *const c_int,
    pub idesc: *mut sift_abi::PgTupleDesc,
    pub bare_bytea: bool,
    pub whole_jsonb: bool,
    pub infix: bool,
    pub key_leaf: Option<unsafe extern "C" fn(*const c_void, c_int, *const c_char, c_int) -> c_int>,
    pub key_leaf_arg: *const c_void,
    pub recheck: bool,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CColKeys);
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScanKeyView {
    pub sk_flags: c_int,
    pub sk_attno: i16,
    pub sk_strategy: u16,
    pub sk_subtype: u32,
    pub sk_collation: u32,
    pub sk_argument: usize,
    pub coltype: u32,
    pub argtype: u32,
    pub typmod: i32,
    pub att_typmod: i32,
    pub is_range_type: bool,
}
#[cfg(feature = "host-pg")]
#[derive(Copy, Clone, Debug)]
pub struct CReloptDesc {
    pub kind: c_int,
    pub name: *const c_char,
    pub desc: *const c_char,
    pub default_int: c_int,
    pub min_int: c_int,
    pub max_int: c_int,
    pub default_real: f64,
    pub min_real: f64,
    pub max_real: f64,
    pub default_bool: bool,
    pub default_str: *const c_char,
    pub validator_id: c_int,
    pub lockmode: c_int,
}
#[cfg(feature = "host-pg")]
/// Prefix of `SiftRows` in `src/col/granule/granule.h` needed by `sift_row_pack_build`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRowsHeadC {
    pub nrows: c_int,
    pub ncols: c_int,
    pub tid: *const u64,
    pub xmin: *const u32,
    pub cmin: *const u32,
    pub cols: *const SiftColInC,
}
/// C-ABI mirror of `SiftColDict` in `src/col/api/source.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColDictC {
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub id: u64,
    pub order: Option<unsafe extern "C" fn(octx: *const c_void, rows: u64) -> *const u32>,
    pub octx: *const c_void,
    pub get: Option<
        unsafe extern "C" fn(
            gctx: *const c_void,
            code: u32,
            len: *mut u32,
            buf: *mut c_char,
        ) -> *const c_char,
    >,
    pub gctx: *const c_void,
}
sift_pg_base::from_zeros!(SiftColDictC);
/// C-ABI mirror of `SiftColValue` in `src/col/api/leaf.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColValueC {
    pub v: usize,
    pub len: u32,
    pub lo: i64,
    pub isnull: bool,
    pub overflow: bool,
    pub xp: *const c_char,
    pub xplen: u32,
    pub tag: u8,
}
sift_pg_base::from_zeros!(SiftColValueC);
impl SiftColValueC {
    #[inline]
    pub fn as_str_ptr(&self) -> *const u8 {
        self.v as *const u8
    }
}
pub const SIFT_KTAB_MEAS: usize = 2;
/// C-ABI mirror of `SiftCDictLook` in `src/col/api/predicate.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCDictLookC {
    pub find: unsafe extern "C" fn(look: *const SiftCDictLookC, s: *const c_char, len: u32) -> i64,
    pub match_fn: unsafe extern "C" fn(
        look: *const SiftCDictLookC,
        op: c_int,
        c: *const SiftColValueC,
        nvals: c_int,
        lut: *mut u64,
    ) -> u32,
    pub str_fn: unsafe extern "C" fn(
        look: *const SiftCDictLookC,
        code: u32,
        len: *mut u32,
    ) -> *const c_char,
}
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftColIn` in `src/col/granule/granule.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColInC {
    pub kind: u32,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const c_char,
    pub slen: *const u32,
    pub isnull: *const bool,
    pub tag: *const u8,
    pub hint: u8,
    pub key_leaf: bool,
    pub scale: u8,
    pub group1: u16,
    pub eoff: *const u32,
    pub xpay: *const *const c_char,
    pub xplen: *const u32,
    pub dcode: *const u32,
    pub pdict: *const SiftDictEncC,
    pub astext: bool,
    pub promo: *const c_void,
}
/// C-ABI mirror of `SiftCHistDim` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCHistDimC {
    pub leaf: c_int,
    pub ngroups: u32,
    pub has_null: bool,
    pub minmax: bool,
    pub nmeas: c_int,
    pub meas: [i16; SIFT_PAGG_MAX_MEAS],
    pub key: *mut i64,
    pub count: *mut u32,
    pub nn: [*mut u32; SIFT_PAGG_MAX_MEAS],
    pub sum: [*mut SiftW128C; SIFT_PAGG_MAX_MEAS],
    pub sumf: [*mut f64; SIFT_PAGG_MAX_MEAS],
    pub min: [*mut i64; SIFT_PAGG_MAX_MEAS],
    pub max: [*mut i64; SIFT_PAGG_MAX_MEAS],
}
sift_pg_base::from_zeros!(SiftCHistDimC);
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftDictEnc` in `src/col/granule/granule.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDictEncC {
    pub n: u32,
    pub p: *const *const c_char,
    pub len: *const u32,
    pub row_codes: *mut u32,
    pub nrows: c_int,
}
pub const DICT_BLOCK: usize = 64;
pub const DICT_BLOCK_RAW_MAX: usize = DICT_BLOCK * (SIFT_COL_DICT_MAX_ENTRY + 1);
pub const DICT_BLOCK_HEAD: usize = 4;
/// C-ABI mirror of `SiftCPackPar` in `src/col/f1/portable.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCPackParC {
    pub dense: u8,
    pub rbits: u8,
    pub pbits: u8,
    pub zero0: u8,
    pub nbuckets: u32,
    pub kmin: i64,
    pub pbase: u64,
    pub pmul: u32,
    pub zero1: u32,
}
sift_pg_base::from_zeros!(SiftCPackParC);
/// C-ABI mirror of `SiftCStrPos` in `src/col/f1/gorder/gorder.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCStrPosC {
    pub next: u32,
    pub pos: u32,
    pub olen: u32,
}
/// C-ABI mirror of `SiftCGOrdHdr` in `src/col/f1/gorder/gorder.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCGOrdHdrC {
    pub entries: u32,
    pub values: u32,
    pub chunks: u32,
    pub crows: u32,
    pub ngroups: u32,
    pub gcol: c_int,
    pub collid: u32,
    pub strbytes: u32,
    pub head: u32,
    pub vtotal: u32,
    pub quant: u32,
    pub strperm: bool,
    pub gbits: u8,
    pub sbits: u8,
}
/// C-ABI mirror of `SiftCGOrdSeek` in `src/col/f1/gorder/gorder.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCGOrdSeekC {
    pub kb: *const u8,
    pub ab: *const u8,
    pub m: u32,
    pub nb: u32,
    pub ob: u32,
    pub wa: u32,
    pub scale: u64,
    pub amin: u64,
    pub fence: [i64; SIFT_CGORD_SUBS],
    pub koff: [u32; SIFT_CGORD_SUBS + 1],
    pub aoff: [u32; SIFT_CGORD_SUBS + 1],
    pub kw: *const u8,
    pub am: *const u8,
}
sift_pg_base::from_zeros!(SiftCGOrdSeekC);
#[cfg(feature = "host-pg")]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct MapKey {
    pub part_id: u64,
    pub part_gen: u64,
    pub loc: RelFileLocator,
    pub granule: u32,
    pub mvcc: bool,
}
pub const SIFT_CGORD_SUBS: usize = 512 / SIFT_CGORD_SUB;
pub const SIFT_CGORD_SUB: usize = 32;
