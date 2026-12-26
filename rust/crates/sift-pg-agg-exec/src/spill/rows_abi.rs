//! Live Rust C-ABI cutover for `src/agg/group/rows.c` — frozen-table row
//! diversion, radix-partitioned BufFile spill, tuplesort fallback, replay into
//! recycled hash tables, and held-group buffering for raising aggregates.
//!
//! All potentially-throwing PG operations (BufFile, tuplesort, MemoryContext,
//! detoast, datumCopy, group_update_set, etc.) run behind `SIFT_HOST_TRY`
//! trampolines in `src/agg/exec/r3_aex_shells_w7.c`.

pub use crate::host::sift_par_pool_threads;
pub use crate::vexpr::agg_kern::sift_aggk_hash_bytes;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::agg::SIFT_VEC_WORDS;
pub use sift_abi::agg::{
    SAGG_C_TEXT, SAGG_MAX, SAGG_MIN, SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32,
    SVEC_I64, SVEC_NUM64, SVEC_NUM256, SVEC_STRVIEW,
};
pub use sift_abi::pg::BLCKSZ;

pub const ROW_PARTS: usize = 32;
pub const ROW_STAGE: u64 = 32 * 1024;
pub const ROW_STAGE_MIN: u64 = 1024;
pub const ROW_MAX_LEVEL: u32 = 6;
pub use sift_pg_base::abi::consts::SIFT_VEC_ALIGN;
pub use sift_pg_base::abi::consts::SIFT_VEC_PAD;
pub const VEC_BYTES: usize = SIFT_VEC_LEN * 32 + SIFT_VEC_PAD + SIFT_VEC_ALIGN;
pub const ROW_VALID: u8 = 1;
pub const ROW_NAN: u8 = 2;
pub const ROW_FLAGS: u8 = ROW_VALID | ROW_NAN;
pub const ROW_TAG_SHIFT: u8 = 2;
pub const ROW_HASH: usize = 6;
pub const ROW_FIXED: usize = ROW_HASH + 8;
pub const SORT_HEAD: usize = 16;
pub use sift_pg_base::abi::consts::MAX_ALLOC_SIZE;

pub const AGGA_SUM_F64_ROW: i32 = 6;
pub use crate::consts::AGG_RESET_RECYCLE;
pub use crate::consts::SIFT_GPU_OFF;

pub const SIZEOF_AGG_SET: usize = 2616;
pub const SIZEOF_AGG_CALL: usize = 424;

// SiftAggGroup offsets
pub const G_SPEC: usize = 0;
pub const G_GKEYS: usize = 8;
pub const G_MERGE_CELLS: usize = 17;
pub const G_CX: usize = 24;
pub const G_NSETS: usize = 32;
pub const G_SET: usize = 40;
pub const G_FOLD: usize = 48;
pub const G_NDIST: usize = 76;
pub const G_BUDGET: usize = 208;
pub const G_SPILLED: usize = 480;
pub const G_MAY_OVERFLOW: usize = 481;
pub const G_MERGE_RAISES: usize = 483;
pub const G_OWN_RECS: usize = 485;
pub const G_SEL: usize = 1472;
pub const G_SLOTS: usize = 54736;
pub const G_TX: usize = 71152;
pub const G_GEN: usize = 71176;
pub const G_FROZEN: usize = 71192;
pub const G_ROWS: usize = 71200;
pub const G_ROW_PREPARE: usize = 71208;
pub const G_ROW_PREPARE_ARG: usize = 71216;

// AggSet offsets
pub const SET_NK: usize = 12;
pub const SET_KIDX: usize = 16;
pub const SET_HT: usize = 192;
pub const SET_TLHT: usize = 304;
pub const SET_FROZEN: usize = 2608;

// SiftSaltedHT offsets
pub const HT_COUNT: usize = 24;
pub const HT_LOCK_AT: usize = 32;

// SiftTextArena
pub const TARENA_CAP: usize = 16;

// SiftAggSpec / SiftAggCall
pub const SPEC_NKEYS: usize = 104;
pub const SPEC_NAGGS: usize = 120;
pub const SPEC_AGG: usize = 128;
pub const SPEC_EXT: usize = 6904;
pub const CALL_KIND: usize = 0;
pub const CALL_ARG_TYPID: usize = 8;

// SiftGranuleDict
pub const GDICT_OFF: usize = 8;
pub const GDICT_BYTES: usize = 16;

#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct SiftHugeBytes {
    pub cx: *mut c_void,
    pub buf: *mut u8,
    pub len: usize,
    pub cap: usize,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct SiftVec {
    pub data: *mut c_void,
    pub valid: *mut u64,
    pub sel: *mut u16,
    pub len: u16,
    pub all_valid: bool,
    pub dense: bool,
    pub vtype: i32,
    pub scale: i16,
    pub _pad0: [u8; 6],
    pub dict: *const c_void,
    pub nan: *const u64,
    pub typid: u32,
    pub typlen: i16,
    pub typbyval: bool,
    pub _pad1: u8,
}

impl Default for SiftVec {
    fn default() -> Self {
        // SAFETY: All-zero SiftVec is a valid zero-initialized C struct.
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C, align(16))]
#[derive(Debug, Copy, Clone)]
pub struct SiftStrView {
    pub len: u32,
    pub prefix: [u8; 4],
    pub u: u64,
}

#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct RowSlot {
    pub vec: SiftVec,
    pub tag: u8,
    pub typlen: i16,
    pub typbyval: bool,
    pub typid: u32,
    pub data: *mut u8,
    pub valid: [u64; SIFT_VEC_WORDS],
    pub nan: [u64; SIFT_VEC_WORDS],
    pub bytes: SiftHugeBytes,
    pub all_valid: bool,
    pub any_nan: bool,
}

#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct RowHead {
    pub tag: u8,
    pub flags: u8,
    pub scale: i16,
    pub typid: u32,
    pub typlen: i16,
    pub typbyval: bool,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct RowInput {
    pub head: RowHead,
    pub payload: *const u8,
    pub len: u32,
}

impl Default for RowInput {
    fn default() -> Self {
        Self {
            head: RowHead::default(),
            payload: ptr::null(),
            len: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct RowFile {
    pub file: *mut c_void,
    pub level: u32,
    pub rows: u64,
    pub sort: bool,
}

impl Default for RowFile {
    fn default() -> Self {
        Self {
            file: ptr::null_mut(),
            level: 0,
            rows: 0,
            sort: false,
        }
    }
}

#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct SiftAggFifo {
    pub row_cx: *mut c_void,
    pub store: *mut c_void,
}

#[repr(C)]
#[derive(Debug)]
pub struct AggRows {
    pub cx: *mut c_void,
    pub level: u32,
    pub input_rows: u64,
    pub out: [RowFile; ROW_PARTS],
    pub stage: [*mut u8; ROW_PARTS],
    pub used: [u32; ROW_PARTS],
    pub nparts: u32,
    pub stage_bytes: u32,
    pub sort: *mut c_void,
    pub next_sorted: *const u8,
    pub batch_bytes: u64,
    pub pending: *mut RowFile,
    pub npending: i32,
    pub cap: i32,
    pub rec: SiftHugeBytes,
    pub puts: u64,
    pub bytes: u64,
    pub frozen_text_cap: u64,
    pub nslots: i32,
    pub set: i32,
    pub n: u16,
    pub slot: *mut RowSlot,
    pub input: *mut RowInput,
    pub keyvec: *mut *mut c_void,
    pub argvec: *mut *mut c_void,
    pub in_buf: SiftHugeBytes,
    pub hold: i8,
    pub held: SiftAggFifo,
    pub held_slot: *mut c_void,
}

pub use crate::spill::group_abi::sift_r3_sp_agg_class;

#[inline]
pub unsafe fn sift_agg_genkeys_is(gk: *const c_void, k: c_int) -> bool {
    unsafe { crate::host::genkeys_sift_agg_genkeys_is(gk.cast(), k) }
}

#[inline]
pub unsafe fn sift_agg_genkeys_vec_hash(
    gk: *const c_void,
    k: c_int,
    v: *const c_void,
    r: u16,
) -> u32 {
    unsafe { crate::host::sift_agg_genkeys_vec_hash(gk.cast_mut().cast(), k, v.cast(), r) }
}

pub use crate::leaf::{
    sift_r3_rw_acc_op, sift_r3_rw_alloc_rows, sift_r3_rw_buffile_read_rec,
    sift_r3_rw_compact_flush, sift_r3_rw_free_resources, sift_r3_rw_gpu_mode,
    sift_r3_rw_group_finish, sift_r3_rw_hbytes_align, sift_r3_rw_hbytes_init, sift_r3_rw_held_next,
    sift_r3_rw_hold_groups, sift_r3_rw_init_slot, sift_r3_rw_put_datum_byref,
    sift_r3_rw_row_prepare, sift_r3_rw_sets_unfold, sift_r3_rw_sort_begin, sift_r3_rw_sort_end,
    sift_r3_rw_sort_get_bytea, sift_r3_rw_sort_perform, sift_r3_rw_sort_put_bytea,
    sift_r3_rw_spec_nvec, sift_r3_rw_update_set, sift_r3_sp_hbytes_put,
    sift_r3_sp_hbytes_room_zero,
};

#[inline]
pub unsafe fn rd<T: Copy>(base: *const c_void, off: usize) -> T {
    // SAFETY: Caller supplies valid pointer and measured field offset.
    unsafe { ptr::read(base.cast::<u8>().add(off).cast::<T>()) }
}

#[inline]
pub unsafe fn wr<T>(base: *mut c_void, off: usize, val: T) {
    // SAFETY: Caller supplies valid mutable pointer and measured field offset.
    unsafe { ptr::write(base.cast::<u8>().add(off).cast::<T>(), val) }
}

#[inline]
pub unsafe fn fp(base: *const c_void, off: usize) -> *const c_void {
    // SAFETY: Caller supplies valid pointer and offset within struct.
    unsafe { base.cast::<u8>().add(off).cast::<c_void>() }
}

#[inline]
pub unsafe fn set_at(g: *const c_void, s: i32) -> *const c_void {
    // SAFETY: s is in 0..g.nsets.
    unsafe {
        rd::<*const u8>(g, G_SET)
            .add((s as usize) * SIZEOF_AGG_SET)
            .cast()
    }
}

#[inline]
pub unsafe fn set_at_mut(g: *mut c_void, s: i32) -> *mut c_void {
    // SAFETY: s is in 0..g.nsets.
    unsafe {
        rd::<*mut u8>(g, G_SET)
            .add((s as usize) * SIZEOF_AGG_SET)
            .cast()
    }
}

#[inline]
pub fn aggk_hash1(mut x: u64) -> u64 {
    x = (x ^ (x >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^ (x >> 32)
}

#[inline]
pub fn prevpower2_32(x: u32) -> u32 {
    if x == 0 {
        0
    } else {
        1u32 << (31 - x.leading_zeros())
    }
}

#[inline]
pub fn vec_cell_size(t: i32) -> usize {
    match t as u32 {
        SVEC_BOOL => 1,
        SVEC_I32 | SVEC_DICT32 => 4,
        SVEC_I64 | SVEC_F64 | SVEC_NUM64 | SVEC_DATUM => 8,
        SVEC_NUM256 => 32,
        _ => 16,
    }
}

#[inline]
pub fn type_is_string(t: i32) -> bool {
    t == (SVEC_STRVIEW as i32) || t == (SVEC_DICT32 as i32)
}

#[inline]
pub unsafe fn vec_is_valid(v: *const SiftVec, r: u16) -> bool {
    // SAFETY: v points to a valid SiftVec.
    unsafe {
        let vv = &*v;
        vv.all_valid || (((*vv.valid.add((r >> 6) as usize) >> (r & 63)) & 1) != 0)
    }
}

#[inline]
pub unsafe fn vec_nan_at(v: *const SiftVec, r: u16) -> bool {
    // SAFETY: v points to a valid SiftVec.
    unsafe {
        let vv = &*v;
        !vv.nan.is_null() && (((*vv.nan.add((r >> 6) as usize) >> (r & 63)) & 1) != 0)
    }
}

#[inline]
pub unsafe fn vec_int(v: *const SiftVec, r: u16) -> i64 {
    // SAFETY: v points to a valid integer SiftVec.
    unsafe {
        let vv = &*v;
        match vv.vtype as u32 {
            SVEC_I32 => *vv.data.cast::<i32>().add(r as usize) as i64,
            SVEC_BOOL => *vv.data.cast::<u8>().add(r as usize) as i64,
            _ => *vv.data.cast::<i64>().add(r as usize),
        }
    }
}

#[inline]
pub unsafe fn strview_bytes(s: *const SiftStrView) -> *const u8 {
    // SAFETY: s points to a valid SiftStrView.
    unsafe {
        if (*s).len <= 12 {
            s.cast::<u8>().add(4)
        } else {
            (*s).u as usize as *const u8
        }
    }
}

#[inline]
pub unsafe fn string_of(v: *const SiftVec, r: u16) -> (*const u8, u32) {
    // SAFETY: v is SVEC_STRVIEW or SVEC_DICT32.
    unsafe {
        let vv = &*v;
        if vv.vtype == (SVEC_STRVIEW as i32) {
            let s = vv.data.cast::<SiftStrView>().add(r as usize);
            (strview_bytes(s), (*s).len)
        } else {
            let dict = vv.dict;
            let off: *const u32 = rd(dict, GDICT_OFF);
            let bytes: *const u8 = rd(dict, GDICT_BYTES);
            let code = *vv.data.cast::<u32>().add(r as usize) as usize;
            let len = *off.add(code + 1) - *off.add(code);
            (bytes.add(*off.add(code) as usize), len)
        }
    }
}
