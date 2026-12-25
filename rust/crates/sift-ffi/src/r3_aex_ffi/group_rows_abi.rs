//! Live Rust C-ABI cutover for `src/agg/group/rows.c` — frozen-table row
//! diversion, radix-partitioned BufFile spill, tuplesort fallback, replay into
//! recycled hash tables, and held-group buffering for raising aggregates.
//!
//! All potentially-throwing PG operations (BufFile, tuplesort, MemoryContext,
//! detoast, datumCopy, group_update_set, etc.) run behind `SIFT_HOST_TRY`
//! trampolines in `src/agg/exec/r3_aex_shells_w7.c`.

pub(super) use crate::r3_agv_ffi::kern::sift_aggk_hash_bytes;
pub(super) use crate::r3_csys_ffi::par_pool::sift_par_pool_threads;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::agg::SIFT_VEC_WORDS;
pub(super) use sift_abi::agg::{
    SAGG_C_TEXT, SAGG_MAX, SAGG_MIN, SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32,
    SVEC_I64, SVEC_NUM64, SVEC_NUM256, SVEC_STRVIEW,
};
pub(super) use sift_abi::pg::BLCKSZ;

use sift_abi::{SiftErrBuf, SiftStatus};

pub(super) const ROW_PARTS: usize = 32;
pub(super) const ROW_STAGE: u64 = 32 * 1024;
pub(super) const ROW_STAGE_MIN: u64 = 1024;
pub(super) const ROW_MAX_LEVEL: u32 = 6;
pub(crate) const SIFT_VEC_PAD: usize = 64;
pub(crate) const SIFT_VEC_ALIGN: usize = 64;
pub(super) const VEC_BYTES: usize = SIFT_VEC_LEN * 32 + SIFT_VEC_PAD + SIFT_VEC_ALIGN;
pub(super) const ROW_VALID: u8 = 1;
pub(super) const ROW_NAN: u8 = 2;
pub(super) const ROW_FLAGS: u8 = ROW_VALID | ROW_NAN;
pub(super) const ROW_TAG_SHIFT: u8 = 2;
pub(super) const ROW_HASH: usize = 6;
pub(super) const ROW_FIXED: usize = ROW_HASH + 8;
pub(super) const SORT_HEAD: usize = 16;
pub(super) const MAX_ALLOC_SIZE: usize = 1_073_741_823;

pub(super) const AGGA_SUM_F64_ROW: i32 = 6;
pub(super) const SIFT_GPU_OFF: i32 = 0;
pub(super) const AGG_RESET_RECYCLE: i32 = 2;

pub(super) const SIZEOF_AGG_SET: usize = 2616;
pub(super) const SIZEOF_AGG_CALL: usize = 424;

// SiftAggGroup offsets
pub(super) const G_SPEC: usize = 0;
pub(super) const G_GKEYS: usize = 8;
pub(super) const G_MERGE_CELLS: usize = 17;
pub(super) const G_CX: usize = 24;
pub(super) const G_NSETS: usize = 32;
pub(super) const G_SET: usize = 40;
pub(super) const G_FOLD: usize = 48;
pub(super) const G_NDIST: usize = 76;
pub(super) const G_BUDGET: usize = 208;
pub(super) const G_SPILLED: usize = 480;
pub(super) const G_MAY_OVERFLOW: usize = 481;
pub(super) const G_MERGE_RAISES: usize = 483;
pub(super) const G_OWN_RECS: usize = 485;
pub(super) const G_SEL: usize = 1472;
pub(super) const G_SLOTS: usize = 54736;
pub(super) const G_TX: usize = 71152;
pub(super) const G_GEN: usize = 71176;
pub(super) const G_FROZEN: usize = 71192;
pub(super) const G_ROWS: usize = 71200;
pub(super) const G_ROW_PREPARE: usize = 71208;
pub(super) const G_ROW_PREPARE_ARG: usize = 71216;

// AggSet offsets
pub(super) const SET_NK: usize = 12;
pub(super) const SET_KIDX: usize = 16;
pub(super) const SET_HT: usize = 192;
pub(super) const SET_TLHT: usize = 304;
pub(super) const SET_FROZEN: usize = 2608;

// SiftSaltedHT offsets
pub(super) const HT_COUNT: usize = 24;
pub(super) const HT_LOCK_AT: usize = 32;

// SiftTextArena
pub(super) const TARENA_CAP: usize = 16;

// SiftAggSpec / SiftAggCall
pub(super) const SPEC_NKEYS: usize = 104;
pub(super) const SPEC_NAGGS: usize = 120;
pub(super) const SPEC_AGG: usize = 128;
pub(super) const SPEC_EXT: usize = 6904;
pub(super) const CALL_KIND: usize = 0;
pub(super) const CALL_ARG_TYPID: usize = 8;

// SiftGranuleDict
pub(super) const GDICT_OFF: usize = 8;
pub(super) const GDICT_BYTES: usize = 16;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct SiftHugeBytes {
    pub(super) cx: *mut c_void,
    pub(super) buf: *mut u8,
    pub(super) len: usize,
    pub(super) cap: usize,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct SiftVec {
    pub(super) data: *mut c_void,
    pub(super) valid: *mut u64,
    pub(super) sel: *mut u16,
    pub(super) len: u16,
    pub(super) all_valid: bool,
    pub(super) dense: bool,
    pub(super) vtype: i32,
    pub(super) scale: i16,
    pub(super) _pad0: [u8; 6],
    pub(super) dict: *const c_void,
    pub(super) nan: *const u64,
    pub(super) typid: u32,
    pub(super) typlen: i16,
    pub(super) typbyval: bool,
    pub(super) _pad1: u8,
}

impl Default for SiftVec {
    fn default() -> Self {
        // SAFETY: All-zero SiftVec is a valid zero-initialized C struct.
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C, align(16))]
#[derive(Copy, Clone)]
pub(super) struct SiftStrView {
    pub(super) len: u32,
    pub(super) prefix: [u8; 4],
    pub(super) u: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct RowSlot {
    pub(super) vec: SiftVec,
    pub(super) tag: u8,
    pub(super) typlen: i16,
    pub(super) typbyval: bool,
    pub(super) typid: u32,
    pub(super) data: *mut u8,
    pub(super) valid: [u64; SIFT_VEC_WORDS],
    pub(super) nan: [u64; SIFT_VEC_WORDS],
    pub(super) bytes: SiftHugeBytes,
    pub(super) all_valid: bool,
    pub(super) any_nan: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct RowHead {
    pub(super) tag: u8,
    pub(super) flags: u8,
    pub(super) scale: i16,
    pub(super) typid: u32,
    pub(super) typlen: i16,
    pub(super) typbyval: bool,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct RowInput {
    pub(super) head: RowHead,
    pub(super) payload: *const u8,
    pub(super) len: u32,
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
#[derive(Copy, Clone)]
pub(super) struct RowFile {
    pub(super) file: *mut c_void,
    pub(super) level: u32,
    pub(super) rows: u64,
    pub(super) sort: bool,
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
#[derive(Copy, Clone, Default)]
pub(super) struct SiftAggFifo {
    pub(super) row_cx: *mut c_void,
    pub(super) store: *mut c_void,
}

#[repr(C)]
pub(super) struct AggRows {
    pub(super) cx: *mut c_void,
    pub(super) level: u32,
    pub(super) input_rows: u64,
    pub(super) out: [RowFile; ROW_PARTS],
    pub(super) stage: [*mut u8; ROW_PARTS],
    pub(super) used: [u32; ROW_PARTS],
    pub(super) nparts: u32,
    pub(super) stage_bytes: u32,
    pub(super) sort: *mut c_void,
    pub(super) next_sorted: *const u8,
    pub(super) batch_bytes: u64,
    pub(super) pending: *mut RowFile,
    pub(super) npending: i32,
    pub(super) cap: i32,
    pub(super) rec: SiftHugeBytes,
    pub(super) puts: u64,
    pub(super) bytes: u64,
    pub(super) frozen_text_cap: u64,
    pub(super) nslots: i32,
    pub(super) set: i32,
    pub(super) n: u16,
    pub(super) slot: *mut RowSlot,
    pub(super) input: *mut RowInput,
    pub(super) keyvec: *mut *mut c_void,
    pub(super) argvec: *mut *mut c_void,
    pub(super) in_buf: SiftHugeBytes,
    pub(super) hold: i8,
    pub(super) held: SiftAggFifo,
    pub(super) held_slot: *mut c_void,
}

pub(super) use super::group_spill_abi::sift_r3_sp_agg_class;

#[inline]
pub(super) unsafe fn sift_agg_genkeys_is(gk: *const c_void, k: c_int) -> bool {
    unsafe { crate::r3_apv_ffi::core_a::genkeys::sift_agg_genkeys_is(gk.cast(), k) }
}

#[inline]
pub(super) unsafe fn sift_agg_genkeys_vec_hash(
    gk: *const c_void,
    k: c_int,
    v: *const c_void,
    r: u16,
) -> u32 {
    unsafe {
        crate::r3_apv_ffi::core_a::genkeys::sift_agg_genkeys_vec_hash(
            gk.cast_mut().cast(),
            k,
            v.cast(),
            r,
        )
    }
}

pub(super) use super::leaf::{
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
pub(super) unsafe fn rd<T: Copy>(base: *const c_void, off: usize) -> T {
    // SAFETY: Caller supplies valid pointer and measured field offset.
    unsafe { ptr::read(base.cast::<u8>().add(off).cast::<T>()) }
}

#[inline]
pub(super) unsafe fn wr<T>(base: *mut c_void, off: usize, val: T) {
    // SAFETY: Caller supplies valid mutable pointer and measured field offset.
    unsafe { ptr::write(base.cast::<u8>().add(off).cast::<T>(), val) }
}

#[inline]
pub(super) unsafe fn fp(base: *const c_void, off: usize) -> *const c_void {
    // SAFETY: Caller supplies valid pointer and offset within struct.
    unsafe { base.cast::<u8>().add(off).cast::<c_void>() }
}

#[inline]
pub(super) unsafe fn set_at(g: *const c_void, s: i32) -> *const c_void {
    // SAFETY: s is in 0..g.nsets.
    unsafe {
        rd::<*const u8>(g, G_SET)
            .add((s as usize) * SIZEOF_AGG_SET)
            .cast()
    }
}

#[inline]
pub(super) unsafe fn set_at_mut(g: *mut c_void, s: i32) -> *mut c_void {
    // SAFETY: s is in 0..g.nsets.
    unsafe {
        rd::<*mut u8>(g, G_SET)
            .add((s as usize) * SIZEOF_AGG_SET)
            .cast()
    }
}

#[inline]
pub(super) fn aggk_hash1(mut x: u64) -> u64 {
    x = (x ^ (x >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^ (x >> 32)
}

#[inline]
pub(super) fn prevpower2_32(x: u32) -> u32 {
    if x == 0 {
        0
    } else {
        1u32 << (31 - x.leading_zeros())
    }
}

#[inline]
pub(super) fn vec_cell_size(t: i32) -> usize {
    match t as u32 {
        SVEC_BOOL => 1,
        SVEC_I32 | SVEC_DICT32 => 4,
        SVEC_I64 | SVEC_F64 | SVEC_NUM64 | SVEC_DATUM => 8,
        SVEC_NUM256 => 32,
        _ => 16,
    }
}

#[inline]
pub(super) fn type_is_string(t: i32) -> bool {
    t == (SVEC_STRVIEW as i32) || t == (SVEC_DICT32 as i32)
}

#[inline]
pub(super) unsafe fn vec_is_valid(v: *const SiftVec, r: u16) -> bool {
    // SAFETY: v points to a valid SiftVec.
    unsafe {
        let vv = &*v;
        vv.all_valid || (((*vv.valid.add((r >> 6) as usize) >> (r & 63)) & 1) != 0)
    }
}

#[inline]
pub(super) unsafe fn vec_nan_at(v: *const SiftVec, r: u16) -> bool {
    // SAFETY: v points to a valid SiftVec.
    unsafe {
        let vv = &*v;
        !vv.nan.is_null() && (((*vv.nan.add((r >> 6) as usize) >> (r & 63)) & 1) != 0)
    }
}

#[inline]
pub(super) unsafe fn vec_int(v: *const SiftVec, r: u16) -> i64 {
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
pub(super) unsafe fn strview_bytes(s: *const SiftStrView) -> *const u8 {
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
pub(super) unsafe fn string_of(v: *const SiftVec, r: u16) -> (*const u8, u32) {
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
