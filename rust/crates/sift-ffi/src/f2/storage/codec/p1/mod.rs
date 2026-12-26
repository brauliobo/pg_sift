//! Live C-ABI cutover replacing `src/col/granule/part/codecs.c`,
//! `src/col/f2/build/p1_summary.c`, and `src/col/f2/build/p1_codecs.c`.

pub mod api;
pub mod merge;
pub mod part_codecs;
pub mod summary;
pub mod wire;

#[allow(unused_imports)]
pub use merge::*;
#[allow(unused_imports)]
pub use part_codecs::*;
#[allow(unused_imports)]
pub use summary::*;
#[allow(unused_imports)]
pub use wire::*;

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{CColIn, CColPromo, CPartBuf};
use crate::f2d_storage_ffi::granule_abi::CStringInfoData;
use crate::r3_f2_gp_ffi::granule_abi::{CR3DictEnc, SIFT_CELL_INT};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{CPartSpec, CRowBuf, CRows};

pub const P1_SUM_MAGIC: u32 = 0x5031_5332;
pub const P1_SC_MAGIC: u32 = 0x5343_3230;
pub const P1_HLL_REGS: usize = 512;
pub const P1_DICT_ENTRY_MAX: u32 = 1024;
pub const SIFT_P1_GLOBAL_DICT_CAP: usize = 8192;
pub const SIFT_P1_GLOBAL_BYTES_CAP: usize = 256 * 1024;
pub const SIFT_P1_STR_SAMPLES: usize = 2048;
pub const SIFT_P1_STR_SAMPLE_BYTES: usize = 32 * 1024;
pub const SIFT_P1_F8_SAMPLES: usize = 4096;
pub const SIFT_P1_PREAGG_SAMPLES: usize = 16384;
pub const SIFT_P1_INT_CARD_CAP: usize = 32;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_ZSTD_DICT_MIN_BYTES;
pub use crate::f2::storage::abi::consts::SIFT_DICTS_CHUNK;
pub const SIFT_ZSTD_DICT_MAX_BYTES: usize = 16384;
pub const SIFT_ZSTD_DICT_SAMPLE_CAP: usize = 131_072;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_ZSTD_L2_LEVEL;
pub use crate::f2::storage::abi::consts::SIFT_PAG_DIST_BM_BITS;
pub use crate::f2::storage::abi::consts::SIFT_PREAGG_PLAN_SIZE;

#[inline]
pub(crate) fn dict_pack_nc(kind: c_int, nc: u32) -> u16 {
    ((kind as u16) << 12) | ((nc as u16) & 0x0FFF)
}

#[inline]
pub(crate) fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    k ^= k >> 33;
    k = k.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    k ^= k >> 33;
    k
}

#[inline]
pub(crate) fn rowbuf_values(rb: &CRowBuf, c: usize) -> u32 {
    if crate::r3_f2_gp_ffi::rowbuf_ffi::rowbuf_is_child(rb, c) {
        // SAFETY: `rb.parent[c]` is a valid group column index.
        let p = unsafe { *rb.parent.add(c) } as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *rb.nelem.add(p) }
    } else {
        rb.n as u32
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDictsEntry {
    pub col: u16,
    pub nchunks: u16,
    pub n: u32,
    pub off: u64,
    pub len: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartCodecs {
    pub cx: *mut c_void,
    pub ncols: c_int,
    pub nentries: c_int,
    pub fsst: *mut *mut c_void,
    pub cdict: *mut *mut c_void,
    pub raw: *mut *mut u8,
    pub rawlen: *mut u32,
}

/// C-ABI mirror of `SiftP1ColSummary` (952 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CP1ColSummary {
    pub kind: u8,
    pub hint: u8,
    pub group1: u8,
    pub astext: bool,
    pub dict_overflow: bool,
    pub has_exc: bool,
    pub any_key_present: bool,
    pub any_key_absent: bool,
    pub has_int_range: bool,
    pub int_overflow: bool,
    pub int_ndist: u8,
    pub _pad0: [u8; 5],
    pub int_min: i64,
    pub int_max: i64,
    pub int_seen: [i64; SIFT_P1_INT_CARD_CAP],
    pub non_null_count: u64,
    pub total_str_bytes: u64,
    pub distinct_est_hll: [u64; 64],
    pub dict_bytes: CStringInfoData,
    pub dict_off: *mut u32,
    pub dict_len: *mut u32,
    pub dict_freq: *mut u64,
    pub dict_slots: *mut i32,
    pub dict_n: u32,
    pub dict_cap: u32,
    pub dict_slot_cap: u32,
    pub dict_max: u32,
    pub dict_bytes_max: u32,
    pub nsamples: u32,
    pub sample_cap: u32,
    pub _pad1: u32,
    pub seen: u64,
    pub str_samp: *mut *mut c_char,
    pub str_samp_len: *mut u32,
    pub str_samp_tag: *mut u8,
    pub str_samp_bytes: u64,
    pub f8_samp: *mut f64,
}

/// C-ABI mirror of `SiftP1WorkerSummary` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CP1WorkerSummary {
    pub cx: *mut c_void,
    pub f: *const CF2Rel,
    pub budget: usize,
    pub ncols: c_int,
    pub _pad0: c_int,
    pub total_rows: u64,
    pub cols: *mut CP1ColSummary,
    pub preagg_rb: *mut CRowBuf,
    pub preagg_cap: u32,
    pub _pad1: u32,
    pub preagg_mem_cap: usize,
    pub prng_state: u64,
}

/// C-ABI mirror of `SiftDictLookup` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDictLookup {
    pub slots: *mut i32,
    pub mask: u32,
    pub _pad: u32,
}

/// C-ABI mirror of `SiftP1ScopeCol` (312 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CP1ScopeCol {
    pub dict_overflow: bool,
    pub has_exc: bool,
    pub any_key_present: bool,
    pub any_key_absent: bool,
    pub has_int_range: bool,
    pub int_overflow: bool,
    pub int_ndist: u8,
    pub _pad0: u8,
    pub int_min: i64,
    pub int_max: i64,
    pub int_seen: [i64; SIFT_P1_INT_CARD_CAP],
    pub dict_n: u32,
    pub _pad1: u32,
    pub dict_str: *mut *const c_char,
    pub dict_len: *mut u32,
    pub dict_freq: *mut u64,
}

/// C-ABI mirror of `SiftBuildSharedCodecs` (13616 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CBuildSharedCodecs {
    pub cx: *mut c_void,
    pub ncols: c_int,
    pub _pad0: c_int,
    pub dicts: *mut *mut CR3DictEnc,
    pub dict_hash: *mut CDictLookup,
    pub promos: *mut CColPromo,
    pub npromo: c_int,
    pub _pad1: c_int,
    pub codecs: *mut CPartCodecs,
    pub int_card: *mut u8,
    pub has_preagg_plan: bool,
    pub _pad2: [u8; 7],
    pub preagg_plan: [u8; SIFT_PREAGG_PLAN_SIZE],
    pub point_dir_colmask: u64,
    pub skip_colmask: u64,
    pub dictsec: CPartBuf,
    pub has_dictsec: bool,
    pub _pad3: [u8; 7],
    pub total_rows: u64,
    pub non_null: *mut u64,
    pub scope_cols: *mut CP1ScopeCol,
}

/// Partial C-ABI mirror of `SiftF2Rel` (312 bytes; `spec` at offset 136).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2Rel {
    pub ncols: c_int,
    pub _pad0: c_int,
    pub kinds: *const c_int,
    pub _mid0: [u8; 40],
    pub parent: *const i16,
    pub key_leaf: *const bool,
    pub _mid1: [u8; 64],
    pub spec: CPartSpec,
}

const _: () = assert!(core::mem::size_of::<CDictsEntry>() == 24);
const _: () = assert!(core::mem::size_of::<CPartCodecs>() == 48);
const _: () = assert!(core::mem::size_of::<CP1ColSummary>() == 952);
const _: () = assert!(core::mem::size_of::<CP1WorkerSummary>() == 80);
const _: () = assert!(core::mem::size_of::<CDictLookup>() == 16);
const _: () = assert!(core::mem::size_of::<CP1ScopeCol>() == 312);
const _: () = assert!(core::mem::size_of::<CBuildSharedCodecs>() == 13616);
const _: () = assert!(core::mem::size_of::<CF2Rel>() == 312);

pub use crate::r3_f2_gp_ffi::build_ffi::pg_build::{sift_r3_p1_cdict_disown, sift_r3_p1_cdict_in};

#[inline]
unsafe fn sift_r3_host_mcxt_allocated(cx: *mut c_void, recurse: bool) -> usize {
    unsafe { crate::pg::externs::sift_r3_host_mcxt_allocated(cx, recurse) }
}

#[inline]
pub unsafe fn sift_r3_p1_zstd_train_dict(
    dict: *mut u8,
    cap: usize,
    samples: *const c_void,
    sizes: *const usize,
    ns: u32,
) -> usize {
    unsafe {
        crate::r3_col_ffi::compress::sift_colz_zstd_train_dict(dict.cast(), cap, samples, sizes, ns)
    }
}

#[inline]
pub unsafe fn sift_r3_p1_zstd_compress_zdict(
    cdict: *const c_void,
    src: *const c_void,
    src_len: usize,
    dst: *mut c_void,
    dst_cap: usize,
) -> usize {
    unsafe {
        crate::r3_col_ffi::compress::sift_colz_compress_zdict(
            cdict.cast_mut(),
            src,
            src_len,
            dst,
            dst_cap,
        )
    }
}

#[inline]
pub unsafe fn sift_r3_p1_ctx_mem_allocated(cx: *mut c_void) -> usize {
    unsafe { sift_r3_host_mcxt_allocated(cx, true) }
}

#[inline]
pub unsafe fn sift_r3_p1_mem_release_os(bytes: usize) {
    crate::r3_core_ffi::memtrack::sift_mem_release_os(bytes);
}

#[inline]
pub unsafe extern "C" fn sift_r3_p1_mem_delete_release(cx: *mut c_void) {
    unsafe { crate::r3_core_ffi::memtrack::sift_mem_delete_release(cx) };
}

#[inline]
pub unsafe fn sift_r3_p1_mem_trim_if_free(min_bytes: usize) {
    crate::r3_core_ffi::memtrack::sift_mem_trim_if_free(min_bytes);
}

#[inline]
pub unsafe fn sift_r3_p1_preagg_decl_distinct(decl: *const c_void, col: c_int) -> bool {
    unsafe {
        crate::f2c_preagg_derived_ffi::preagg_decl::sift_preagg_decl_distinct(decl.cast(), col)
    }
}

#[inline]
pub unsafe fn sift_r3_p1_promo_infer_try(
    col: *const CColIn,
    n: c_int,
    out: *mut CColPromo,
    ok_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = crate::f2d_storage_ffi::granule_promo_ffi::sift_promo_infer(
            col.cast(),
            n,
            core::ptr::null(),
            out.cast(),
        );
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn sift_r3_p1_preagg_v2_plan_try(
    rows: *const CRows,
    dicts: *const *const CR3DictEnc,
    gstart: *const c_int,
    ng: c_int,
    plan_out: *mut c_void,
    ok_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = crate::f2c_preagg_derived_ffi::preagg_plan::sift_preagg_v2_plan(
            rows.cast(),
            dicts.cast(),
            gstart,
            ng,
            plan_out.cast(),
        );
    }
    SiftStatus::Ok
}

#[allow(dead_code)]
fn _keep_cell_int() -> u8 {
    SIFT_CELL_INT as u8
}
