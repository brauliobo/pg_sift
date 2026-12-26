//! Shared C-ABI mirrors, constants, and host-safe C hook imports for
//! `granule_part_ffi::{write, write_stream, join}`.

pub use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
pub use sift_abi::col::{
    SIFT_COLTAG_ROOTKEY, SIFT_COLTAG_STRING, SIFT_COLTAG_UNKNOWN, SIFT_COLTAG_UNSURE,
    SIFT_COLTAG_WIDE_BLOB,
};
pub use sift_abi::format::{
    SIFT_BOUND_BYTES, SIFT_F2_FMT_2_4, SIFT_GRANULE_ROWS, SIFT_KEY_ORDER_MAX, SIFT_PAGE_PAYLOAD,
    SIFT_PART_EXT_COL_STATS, SIFT_PART_EXT_KEY_MARKS, SIFT_PART_EXT_PREAGG, SIFT_PART_EXT_ROW_PACK,
    SIFT_PART_EXT_TID_HASH, SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_BUILT,
    SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1, SIFT_PART_FLAG_L0_MICRO,
    SIFT_PART_FLAG_TIME_COLD, SIFT_PART_FLAG_TIME_HOT, SIFT_PART_FLAG_UNFROZEN,
    SIFT_PART_FLAG_UNKEYED, SIFT_ZONE_ALL_INT_EXACT, SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN,
    SIFT_ZONE_KEY_ALL_ABSENT, SIFT_ZONE_KEY_ALL_PRESENT, SIFT_ZONE_KEY_EXACT, SIFT_ZONE_NONE,
};
pub use sift_abi::pg::{FIRST_NORMAL_XID, FROZEN_XID};
mod externs;
pub(crate) use self::externs::{
    dict_enc_n, dict_enc_row_codes_slot, gd_data_off_mut, gd_flags_mut, gd_max_xid_mut,
    gd_min_xid_mut, gd_row_base_mut, gd_single_cmin_mut, gd_tid_max, gd_tid_min, part_granule_rows,
    part_max_xid, part_min_xid, pdesc_ext_flags_mut, pdesc_flags, pdesc_key_hi_mut,
    pdesc_key_hi_ptr, pdesc_key_lo_mut, pdesc_key_lo_ptr, pdesc_part_gen, pdesc_time_max,
    pdesc_time_max_mut, pdesc_time_min, pdesc_time_min_mut, rows_admission, rows_defaults_len,
    rows_defaults_stamp, sift_aux_begin, sift_aux_charge, sift_aux_col_stats, sift_aux_marks,
    sift_cc_policy_tier, sift_colin_slice, sift_key_marks_aux_bytes, sift_maint_stage,
    sift_preagg_decl_dim, sift_preagg_decl_distinct, sift_r3_gpw_agg_totals_add_try,
    sift_r3_gpw_agg_totals_begin_try, sift_r3_gpw_agg_totals_finish_try,
    sift_r3_gpw_agg_totals_join_try, sift_r3_gpw_allow_compact_vers_try,
    sift_r3_gpw_aux_kll_explicit_k, sift_r3_gpw_buf_append_try, sift_r3_gpw_buf_pad8_try,
    sift_r3_gpw_buf_reserve_try, sift_r3_gpw_buf_reset, sift_r3_gpw_buf_zero_try,
    sift_r3_gpw_codecs_free, sift_r3_gpw_codecs_train_try, sift_r3_gpw_col_stats_begin_try,
    sift_r3_gpw_col_stats_finish_try, sift_r3_gpw_col_stats_granule_try,
    sift_r3_gpw_daymask_add_sec_try, sift_r3_gpw_daymask_add_try, sift_r3_gpw_daymask_begin_try,
    sift_r3_gpw_derived_add_try, sift_r3_gpw_derived_begin_try, sift_r3_gpw_derived_finish_try,
    sift_r3_gpw_dict_enc_adopt_try, sift_r3_gpw_dict_enc_build_try,
    sift_r3_gpw_encode_schema_init_try, sift_r3_gpw_f2_granule_rows, sift_r3_gpw_fsst_nsym,
    sift_r3_gpw_granule_encode_buf_try, sift_r3_gpw_granule_tid_end, sift_r3_gpw_indexed_table,
    sift_r3_gpw_is_testing, sift_r3_gpw_join_fill_fn, sift_r3_gpw_key_marks_add_try,
    sift_r3_gpw_key_marks_begin_try, sift_r3_gpw_key_marks_finish_try, sift_r3_gpw_kll_add_sec_try,
    sift_r3_gpw_kll_build_sec_try, sift_r3_gpw_marks_join_try, sift_r3_gpw_meta_minor_try,
    sift_r3_gpw_mstats_begin_try, sift_r3_gpw_mstats_finish_try, sift_r3_gpw_mstats_granule_try,
    sift_r3_gpw_part_granule_dir_try, sift_r3_gpw_part_in_memory_try,
    sift_r3_gpw_part_read_granule_try, sift_r3_gpw_part_read_section_try,
    sift_r3_gpw_part_read_tids_try, sift_r3_gpw_part_write_try, sift_r3_gpw_part_zones_time_bounds,
    sift_r3_gpw_phase_visit, sift_r3_gpw_point_dir_build_try, sift_r3_gpw_preagg_add_try,
    sift_r3_gpw_preagg_begin_for_rows_try, sift_r3_gpw_preagg_finish_try,
    sift_r3_gpw_preagg_join_try, sift_r3_gpw_promo_infer_try, sift_r3_gpw_promo_zone_try,
    sift_r3_gpw_put_str_dict_chunk_try, sift_r3_gpw_range_zone_build_try,
    sift_r3_gpw_range_zone_join_try, sift_r3_gpw_range_zone_types_try,
    sift_r3_gpw_row_pack_build_try, sift_r3_gpw_skip_build_try, sift_r3_gpw_skip_join_try,
    sift_r3_gpw_tid_hash_add_try, sift_r3_gpw_tid_hash_begin_try, sift_r3_gpw_tid_hash_build_try,
    sift_r3_gpw_tid_hash_end_try, sift_r3_gpw_tstride_check, sift_r3_gpw_uniq_filter_sec_try,
    sift_r3_gpw_vers_maybe_compact_try, sift_r3_gpw_write_version_try, sift_r3_gpw_xid_to_fxid,
};

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{CColIn, CGranuleDesc, CPartBuf, CPartDesc};
use crate::f2d_storage_ffi::granule_abi::CGranuleIn;
use crate::r3_f2_gp_ffi::granule_part_ffi::CPartDicts;

#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DICT_KIND_FSST;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DICT_KIND_STR;
pub use crate::f2::storage::abi::consts::SIFT_CHINT_UUID;
pub use crate::f2::storage::abi::consts::SIFT_DICT_KIND_ZSTD;
pub use crate::f2::storage::abi::consts::SIFT_DICTS_CHUNK;
pub use crate::f2::storage::abi::consts::SIFT_FRAME_ROWS;
pub use crate::f2::storage::abi::consts::SIFT_TSTRIDE_ROWS;

pub use crate::f2::storage::abi::consts::SIFT_EXC_CLS_SHORT_STR;
pub use crate::f2::storage::abi::consts::SIFT_EXC_CLS_VALID;
pub use crate::f2::storage::abi::consts::SIFT_EXC_CLS_WIDE_BLOB;
pub const SIFT_MAX_TERM_BYTES: u32 = 255;

pub use crate::f2::storage::abi::consts::SIFT_CENC_STR_PROMO;
pub use crate::f2::storage::abi::consts::SIFT_ENC_KEY_ALL_ABSENT;
pub use crate::f2::storage::abi::consts::SIFT_ENC_KEY_ALL_PRESENT;
pub use crate::f2::storage::abi::consts::SIFT_ENC_KEY_ANY;
pub use crate::f2::storage::abi::consts::SIFT_ENC_MASK;

pub use crate::f2::storage::abi::consts::SIFT_PROMO_NONE;
pub use crate::f2::storage::abi::consts::SIFT_PROMO_PREFIX_INT;

pub use crate::f2::storage::abi::consts::SIFT_GDESC_ALL_FROZEN;
pub use crate::f2::storage::abi::consts::SIFT_GDESC_HAS_PREAGG;
pub use crate::f2::storage::abi::consts::SIFT_GDESC_PREAGG_SKIP;
pub use crate::f2::storage::abi::consts::SIFT_GDESC_SINGLE_XACT;

#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_SCHEMA_EXT_ATTNUM;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_SCHEMA_EXT_PROMO;
pub const SIFT_SCHEMA_EXT_DEFAULTS: u16 = 0x800;

pub use crate::f2::storage::abi::consts::SIFT_PAG_DIST_BM_BITS;
pub use crate::f2::storage::abi::consts::SIFT_PARTHDR_VERSION_2_3;
pub use crate::f2::storage::abi::consts::SIFT_TIER_WARM_L1;
pub const SIFT_PHASE_LOOKUP: c_int = 6;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PHASE_PREAGG;
pub const SIFT_TID_HASH_MIN_ROWS: c_int = 4096;

pub use crate::f2::storage::abi::consts::SIFT_MANIFEST_TIME_COLS;

pub use crate::f2::storage::abi::consts::SIFT_SEC_FLAG_NO_CRC;
pub use crate::f2::storage::abi::consts::SIFT_SEC_FLAG_REQUIRED;

#[allow(unused_imports)]
pub use crate::abi::consts::SEC_ROW_PACK;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_ZONES;
pub use crate::f2::storage::abi::consts::SEC_DICTS;
pub use crate::f2::storage::abi::consts::SEC_GRANULE_DIR;
pub use crate::f2::storage::abi::consts::SEC_GRANULE_TSTRIDE;
pub use crate::f2::storage::abi::consts::SEC_GRANULES;
pub use crate::f2::storage::abi::consts::SEC_PREAGG;
pub use crate::f2::storage::abi::consts::SEC_SCHEMA;
pub use crate::f2::storage::abi::consts::SEC_TID_HASH;
pub use crate::f2::storage::abi::consts::SEC_TID_INDEX;
pub use crate::f2::storage::abi::consts::SEC_TID_OFFSETS;
pub use crate::f2::storage::abi::consts::SEC_VARIANT_EXC;
pub use crate::f2::storage::abi::consts::SEC_VERS;
pub const SEC_PREAGG_SUPER: u16 = 0x0202;
pub use crate::f2::storage::abi::consts::SEC_PREAGG_ROLLUP;
pub const SEC_PREAGG_EXCEPT: u16 = 0x0204;
pub const SEC_SETS: u16 = 0x0205;
pub const SEC_HLL: u16 = 0x0206;
pub const SEC_KTAB: u16 = 0x0207;
pub const SEC_RUNS: u16 = 0x0208;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_JOIN_SOURCE_GENS;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_KEY_MARKS;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_KLL;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_POINT;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_RANGE_ZONES;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_SKIP_INDEX;
pub use crate::f2::storage::abi::consts::SEC_COL_STATS;
pub use crate::f2::storage::abi::consts::SEC_DERIVED_LIST;
pub const SEC_COMPACT_SOURCE_GENS: u16 = 0x0212;
pub const SEC_GRANULE_SOURCE_GENS: u16 = 0x0213;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_COMPACT_LINEAGE;
pub use crate::f2::storage::abi::consts::SEC_AGG_TOTALS;
pub const SEC_UNIQUE_FILTER: u16 = 0x0217;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_GRANULE_STATE;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_TRANSFORM_EVENT;
pub use crate::f2::storage::abi::consts::SEC_MERGEABLE_STATS;
pub use crate::f2::storage::abi::consts::SEC_SCHEMA_DEFAULTS;

#[inline]
pub fn dict_pack_nc(kind: u16, nc: u32) -> u16 {
    (kind << 12) | ((nc as u16) & 0x0FFF)
}

#[inline]
pub fn typealign8(v: u64) -> u64 {
    (v + 7) & !7
}

#[inline]
pub fn xid_is_normal(x: u32) -> bool {
    x >= FIRST_NORMAL_XID
}

#[inline]
pub fn xid_precedes(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

#[inline]
pub fn xid_follows(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

#[inline]
pub fn tid_block_bit(tid: u64) -> u64 {
    1u64 << (((tid >> 16).wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 58)
}

#[inline]
pub fn f8_exact_int(v: f64) -> bool {
    v > -9_007_199_254_740_992.0 && v < 9_007_199_254_740_992.0 && v == (v as i64) as f64
}

/// C-ABI mirror of `SiftZone` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CZone {
    pub lo: u64,
    pub hi: u64,
    pub nnull: u32,
    pub flags: u32,
}

impl CZone {
    #[inline]
    pub fn min_i64(&self) -> i64 {
        self.lo as i64
    }
    #[inline]
    pub fn max_i64(&self) -> i64 {
        self.hi as i64
    }
    #[inline]
    pub fn set_i64(&mut self, lo: i64, hi: i64) {
        self.lo = lo as u64;
        self.hi = hi as u64;
    }
    #[inline]
    pub fn fmin(&self) -> f64 {
        f64::from_bits(self.lo)
    }
    #[inline]
    pub fn fmax(&self) -> f64 {
        f64::from_bits(self.hi)
    }
    #[inline]
    pub fn set_f64(&mut self, lo: f64, hi: f64) {
        self.lo = lo.to_bits();
        self.hi = hi.to_bits();
    }
}

pub use crate::f2::storage::build::scan::sparse_part::CTidIndexEntry;

pub use crate::f2::storage::abi::base::CVariantExcSummary;

/// C-ABI mirror of `SiftColPromo` (8 bytes).
#[allow(unused_imports)]
pub use crate::f2::storage::abi::base::CColPromo;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPartColIdentity {
    pub attnum: i16,
    pub phys_kind: u8,
    pub phys_hint: u8,
    pub phys_scale: u8,
    pub flags: u8,
    pub path_hash16: u16,
}

/// C-ABI mirror of `SiftSecInput` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSecInput {
    pub tag: u16,
    pub flags: u16,
    pub _pad0: u32,
    pub data: *const c_void,
    pub len: u64,
    pub inline_in_header: bool,
    pub _pad1: [u8; 7],
    pub fill: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char)>,
    pub fill_arg: *mut c_void,
}

impl Default for CSecInput {
    fn default() -> Self {
        Self {
            tag: 0,
            flags: 0,
            _pad0: 0,
            data: core::ptr::null(),
            len: 0,
            inline_in_header: false,
            _pad1: [0; 7],
            fill: None,
            fill_arg: core::ptr::null_mut(),
        }
    }
}

/// C-ABI mirror of `SiftPartAdmission` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartAdmission {
    pub started: i64,
    pub before_write: Option<unsafe extern "C" fn(*mut c_void, u64, *mut c_void) -> bool>,
    pub arg: *mut c_void,
}

impl Default for CPartAdmission {
    fn default() -> Self {
        Self {
            started: 0,
            before_write: None,
            arg: core::ptr::null_mut(),
        }
    }
}

/// C-ABI mirror of `SiftPartIn` (112 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartIn {
    pub part_id: u32,
    pub _pad0: u32,
    pub part_gen: u64,
    pub level: u16,
    pub ncols: u16,
    pub flags: u32,
    pub nrows: u64,
    pub ngranules: u32,
    pub granule_rows: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub sections: *const CSecInput,
    pub nsections: c_int,
    pub inline_extent_cap: c_int,
    pub max_extent_blocks: u32,
    pub bulk_tail: bool,
    pub _pad1: [u8; 3],
    pub fmt21_flags: u32,
    pub _pad2: u32,
    pub admission: *const CPartAdmission,
    pub _pad3: u64,
    pub write_out: *mut c_void,
}

impl Default for CPartIn {
    fn default() -> Self {
        Self {
            part_id: 0,
            _pad0: 0,
            part_gen: 0,
            level: 0,
            ncols: 0,
            flags: 0,
            nrows: 0,
            ngranules: 0,
            granule_rows: 0,
            min_xid: 0,
            max_xid: 0,
            sections: core::ptr::null(),
            nsections: 0,
            inline_extent_cap: 0,
            max_extent_blocks: 0,
            bulk_tail: false,
            _pad1: [0; 3],
            fmt21_flags: 0,
            _pad2: 0,
            admission: core::ptr::null(),
            _pad3: 0,
            write_out: core::ptr::null_mut(),
        }
    }
}

/// C-ABI mirror of `SiftGranuleSummaryState` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleSummaryState {
    pub pmin: u64,
    pub pmax: u64,
    pub unfrozen: bool,
    pub _pad0: [u8; 7],
    pub range_zones: *mut CPartBuf,
    pub tstride: *mut CPartBuf,
    pub excs: *mut CPartBuf,
    pub vers: *mut CPartBuf,
    pub col_stats: *mut c_void,
    pub mstats: *mut c_void,
    pub agg_totals: *mut c_void,
    pub comp_bytes: u64,
}

pub use crate::f2::storage::codec::p1::CPartCodecs;

/// C-ABI mirror of `SiftGranuleSource` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleSource {
    pub part_gen: u64,
    pub count: u32,
    pub _pad: u32,
    pub rows: *const u16,
}

/// C-ABI mirror of `SiftAuxBudget` (48 bytes opaque).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CAuxBudget {
    pub raw: [u64; 6],
}

/// C-ABI mirror of `SiftCcPolicy` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CCcPolicy {
    pub mode: u8,
    pub alg: u8,
    pub level: u8,
    pub explicit_encs: u8,
    pub encs: u16,
    pub fast_decode: u8,
    pub _pad: u8,
}

/// C-ABI mirror of `SiftTidHashBuild` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CTidHashBuild {
    pub raw: [u64; 4],
}

/// C-ABI mirror of `SiftF2KllCols` (2052 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2KllCols {
    pub n: c_int,
    pub col: [u16; 256],
    pub k: [u16; 256],
    pub _rest: [u8; 2052 - 4 - 512 - 512],
}

const _: () = assert!(core::mem::size_of::<CZone>() == 24);
const _: () = assert!(core::mem::size_of::<CTidIndexEntry>() == 24);
const _: () = assert!(core::mem::size_of::<CVariantExcSummary>() == 16);
const _: () = assert!(core::mem::size_of::<CColPromo>() == 8);
const _: () = assert!(core::mem::size_of::<CSecInput>() == 48);
const _: () = assert!(core::mem::size_of::<CPartAdmission>() == 24);
const _: () = assert!(core::mem::size_of::<CPartIn>() == 112);
const _: () = assert!(core::mem::size_of::<CGranuleSummaryState>() == 88);
const _: () = assert!(core::mem::size_of::<CPartCodecs>() == 48);
const _: () = assert!(core::mem::size_of::<CGranuleSource>() == 24);

// Verified SiftColIn extra field accessors (sizeof == 120: key_leaf@57, xplen@80, promo@112).
#[inline]
pub fn col_key_leaf(c: *const CColIn) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *c.cast::<u8>().add(57) != 0 }
}
#[inline]
pub fn col_set_key_leaf(c: *mut CColIn, v: bool) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *c.cast::<u8>().add(57) = u8::from(v) }
}
#[inline]
pub fn col_xplen(c: *const CColIn) -> *const u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *c.cast::<u8>().add(80).cast() }
}
#[inline]
pub fn col_promo(c: *const CColIn) -> *const CColPromo {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *c.cast::<u8>().add(112).cast() }
}
#[inline]
pub fn col_set_promo(c: *mut CColIn, p: *const CColPromo) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *c.cast::<u8>().add(112).cast::<*const CColPromo>() = p }
}

// Verified SiftRows accessors (sizeof == 320).
#[inline]
pub fn rows_nrows(r: *const c_void) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(0).cast() }
}
#[inline]
pub fn rows_ncols(r: *const c_void) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(4).cast() }
}
#[inline]
pub fn rows_tid(r: *const c_void) -> *const u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(8).cast() }
}
#[inline]
pub fn rows_xmin(r: *const c_void) -> *const u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(16).cast() }
}
#[inline]
pub fn rows_cmin(r: *const c_void) -> *const u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(24).cast() }
}
#[inline]
pub fn rows_cols(r: *const c_void) -> *const CColIn {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(32).cast() }
}
#[inline]
pub fn rows_keys(r: *const c_void) -> *const [u8; SIFT_BOUND_BYTES] {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(40).cast() }
}
#[inline]
pub fn rows_sort_cols(r: *const c_void) -> *const u16 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(48).cast() }
}
#[inline]
pub fn rows_sort_flags(r: *const c_void) -> *const u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(56).cast() }
}
#[inline]
pub fn rows_nsort(r: *const c_void) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(64).cast() }
}
#[inline]
pub fn rows_key_lo(r: *const c_void) -> *const u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(72).cast() }
}
#[inline]
pub fn rows_key_hi(r: *const c_void) -> *const u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(80).cast() }
}
#[inline]
pub fn rows_preagg(r: *const c_void) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(88).cast() }
}
#[inline]
pub fn rows_defer_preagg(r: *const c_void) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(89).cast() }
}
#[inline]
pub fn rows_preagg_decl(r: *const c_void) -> *const c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(96).cast() }
}
#[inline]
pub fn rows_derived(r: *const c_void) -> *const c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(104).cast() }
}
#[inline]
pub fn rows_preagg_share(r: *const c_void) -> *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(112).cast() }
}
#[inline]
pub fn rows_time_col(r: *const c_void) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(128).cast() }
}
#[inline]
pub fn rows_time_cols(r: *const c_void) -> [c_int; 2] {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(132).cast() }
}
#[inline]
pub fn rows_part_flags(r: *const c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(140).cast() }
}
#[inline]
pub fn rows_compress_alg(r: *const c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(144).cast() }
}
#[inline]
pub fn rows_adopt_dicts(r: *const c_void) -> *const CPartDicts {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(152).cast() }
}
#[inline]
pub fn rows_adopt_str_dicts(r: *const c_void) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(160).cast() }
}
#[inline]
pub fn rows_kll(r: *const c_void) -> *const CF2KllCols {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(168).cast() }
}
#[inline]
pub fn rows_skip_decl(r: *const c_void) -> *const u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(176).cast() }
}
#[inline]
pub fn rows_col_ids(r: *const c_void) -> *const CPartColIdentity {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(184).cast() }
}
#[inline]
pub fn rows_ncol_ids(r: *const c_void) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(192).cast() }
}
#[inline]
pub fn rows_sources(r: *const c_void) -> *const CGranuleSource {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(200).cast() }
}
#[inline]
pub fn rows_source_order(r: *const c_void) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(208).cast() }
}
#[inline]
pub fn rows_nsource_gens(r: *const c_void) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(212).cast() }
}
#[inline]
pub fn rows_granule_ends(r: *const c_void) -> *const u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(216).cast() }
}
#[inline]
pub fn rows_ngranule_ends(r: *const c_void) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(224).cast() }
}
#[inline]
pub fn rows_compact_lineage(r: *const c_void) -> *const c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(232).cast() }
}
#[inline]
pub fn rows_compact_lineage_len(r: *const c_void) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(240).cast() }
}
#[inline]
pub fn rows_transform_event(r: *const c_void) -> *const c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(248).cast() }
}
#[inline]
pub fn rows_transform_event_len(r: *const c_void) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(256).cast() }
}
#[inline]
pub fn rows_granule_state(r: *const c_void) -> *const c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(264).cast() }
}
#[inline]
pub fn rows_granule_state_len(r: *const c_void) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(272).cast() }
}
#[inline]
pub fn rows_bulk_tail(r: *const c_void) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(280).cast() }
}
#[inline]
pub fn rows_defaults(r: *const c_void) -> *const c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(288).cast() }
}
