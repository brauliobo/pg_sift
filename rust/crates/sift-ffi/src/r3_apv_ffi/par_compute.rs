//! Thin C-ABI shim for compute-thread helpers in `src/agg/par/*.c`,
//! backed by safe `sift_vec::par_compute`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_vec::par_compute::{
    ParArenaSizes, pack_valid_from_isnull, par_affine_holds, par_arenas_state_size,
    par_cmp_commute, par_distinct_sizes, par_group_sizes, par_rows_sizes, pin_arenas_fit,
    pin_fit_threads, slice_active_mask,
};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec, SVEC_I64};
use crate::flip5_agg_exec::group_cmp::CSiftArena;
use crate::flip5_agg_exec::par_tseries::CSiftErr;
use crate::guard::{opt_slice, opt_slice_mut};

const SIFT_ERR_ARENA_FULL: u32 = 6;
const SIFT_ERR_SERIAL: u32 = 7;

unsafe extern "C" {
    fn get_hash_memory_limit() -> usize;
}

#[inline]
fn par_thread_hash_bytes(nthreads: c_int) -> u64 {
    // SAFETY: PostgreSQL server exports `get_hash_memory_limit()`.
    let lim = unsafe { get_hash_memory_limit() } as u64;
    (lim / 4) * 3 / (nthreads as u64)
}

#[inline]
unsafe fn arena_alloc(a: *mut CSiftArena, n: usize, align: usize) -> *mut c_void {
    // SAFETY: caller guarantees `a` is a valid `CSiftArena`.
    let ar = unsafe { &mut *a };
    let addr = (ar.base as usize).wrapping_add(ar.used);
    let pad = addr.wrapping_neg() & (align - 1);
    let rem = ar.cap.saturating_sub(ar.used);
    if pad > rem || n > rem - pad {
        return ptr::null_mut();
    }
    let off = ar.used + pad;
    ar.used = off + n;
    if ar.used > ar.high_water {
        ar.high_water = ar.used;
    }
    // SAFETY: `off + n <= ar.cap`.
    unsafe { ar.base.add(off) }.cast::<c_void>()
}

/// C-ABI mirror of `SiftParCol` (`src/agg/par/cols.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParCol {
    pub v: *const i64,
    pub isnull: *const bool,
}

/// C-ABI mirror of `ParSizes` (`src/agg/par/run_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParSizes {
    pub scratch: usize,
    pub work: usize,
    pub state_min: usize,
    pub state_want: usize,
}

impl From<ParArenaSizes> for CParSizes {
    #[inline]
    fn from(s: ParArenaSizes) -> Self {
        Self {
            scratch: s.scratch,
            work: s.work,
            state_min: s.state_min,
            state_want: s.state_want,
        }
    }
}

/// Slices integer columns `fact[0..nfact]` over `[at, at + cnt)` into `SiftVec`s (`sift_rs_par_star_slice`).
///
/// # Safety
/// All arrays must be valid for `nfact` columns and `at + cnt` rows (`cnt <= VEC_LEN`).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_par_star_slice(
    nfact: c_int,
    fact: *const CSiftParCol,
    vec: *mut CSiftVec,
    data: *const *mut i64,
    valid_base: *mut u64,
    at: c_int,
    cnt: c_int,
) {
    let nf = nfact.max(0) as usize;
    let a = at.max(0) as usize;
    let c = cnt.max(0) as usize;
    // SAFETY: `fact`, `vec`, `data`, and `valid_base` cover `nf` columns.
    let (facts, vecs, dsts, valids) = unsafe {
        (
            opt_slice(fact, nf),
            opt_slice_mut(vec, nf),
            opt_slice(data, nf),
            opt_slice_mut(valid_base, nf * VEC_WORDS),
        )
    };
    for i in 0..nf {
        // SAFETY: `facts[i].v`/`isnull` cover `a + c` rows and `dsts[i]` covers `c` rows.
        let (src_v, src_null, dst_v) = unsafe {
            (
                opt_slice(facts[i].v.add(a), c),
                opt_slice(facts[i].isnull.add(a), c),
                opt_slice_mut(dsts[i], c),
            )
        };
        dst_v.copy_from_slice(src_v);
        let valid_slice = &mut valids[i * VEC_WORDS..(i + 1) * VEC_WORDS];
        let nulls = pack_valid_from_isnull(src_null, valid_slice);
        vecs[i] = CSiftVec {
            data: dsts[i].cast::<c_void>(),
            valid: if nulls {
                valid_slice.as_mut_ptr()
            } else {
                ptr::null_mut()
            },
            sel: ptr::null_mut(),
            len: c as u16,
            all_valid: !nulls,
            dense: true,
            r#type: SVEC_I64,
            scale: 0,
            dict: ptr::null(),
            nan: ptr::null(),
            typid: 0,
            typlen: 0,
            typbyval: false,
        };
    }
}

/// Prepares `SiftBatchSel` for a slice `[at, at + cnt)` of `active` bitmap (`sift_rs_par_star_sel`).
/// Returns `n_active`.
///
/// # Safety
/// `bs` and `active` must be valid for `at + cnt` rows (`at % 64 == 0`, `cnt <= VEC_LEN`).
pub(crate) unsafe fn sift_rs_par_star_sel(
    bs: *mut CSiftBatchSel,
    active: *const u64,
    at: c_int,
    cnt: c_int,
) -> u16 {
    let a = at.max(0) as usize;
    let c = (cnt.max(0) as usize).min(VEC_LEN);
    let total_words = (a / 64) + c.div_ceil(64);
    // SAFETY: `bs` is valid and `active` covers `(at / 64) + ceil(cnt / 64)` words.
    let (b, act_s) = unsafe { (&mut *bs, opt_slice(active, total_words)) };
    let na = slice_active_mask(act_s, a, c, &mut b.mask);
    b.n_raw = c as u16;
    b.n_active = na;
    b.all_active = false;
    b.has_sel = false;
    na
}

/// Commutes a `SiftCmpOp` (`sift_rs_par_cmp_commute`).
pub(crate) fn sift_rs_par_cmp_commute(op: u32) -> u32 {
    par_cmp_commute(op)
}

/// Records `SIFT_ERR_ARENA_FULL` (`par_arena_full`).
///
/// # Safety
/// `a` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn par_arena_full(a: *mut CSiftArena, err: *mut CSiftErr) -> bool {
    // SAFETY: `a` and `err` are valid pointers; message is a NUL-terminated static literal.
    unsafe {
        let rem = (*a).cap.saturating_sub((*a).used) as u32;
        crate::core_runtime::shm_par::sift_err_fill(
            err.cast(),
            SIFT_ERR_ARENA_FULL,
            0,
            rem,
            c"the arena of the thread has no room for a granule".as_ptr(),
        );
    }
    false
}

/// Allocates `n * size` bytes (8-byte aligned) in `scratch`, recording `par_arena_full` on failure.
///
/// # Safety
/// `scratch` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn par_rows_array(
    scratch: *mut CSiftArena,
    n: u32,
    size: usize,
    err: *mut CSiftErr,
) -> *mut c_void {
    // SAFETY: `scratch` and `err` are valid.
    unsafe {
        let p = arena_alloc(scratch, (n as usize) * size, 8);
        if p.is_null() {
            par_arena_full(scratch, err);
        }
        p
    }
}

/// Records `SIFT_ERR_SERIAL` with reason `why` (`par_serial`).
///
/// # Safety
/// `err` and `why` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn par_serial(err: *mut CSiftErr, why: *const c_char) -> bool {
    // SAFETY: `err` and `why` are valid.
    unsafe { crate::core_runtime::shm_par::sift_err_fill(err.cast(), SIFT_ERR_SERIAL, 0, 0, why) };
    false
}

/// Computes largest thread count in `[2, max_threads]` for `pinrun` (`sift_rs_pin_fit_threads`).
pub(crate) fn sift_rs_pin_fit_threads(scratch_bytes: usize, max_threads: c_int) -> c_int {
    if max_threads < 2 {
        return 0;
    }
    pin_fit_threads(par_thread_hash_bytes(1), scratch_bytes, max_threads)
}

/// Computes per-thread `(state, sink)` arena sizes for `pinrun` (`sift_rs_pin_arenas_fit`).
///
/// # Safety
/// `state_out` and `sink_out` must be writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_pin_arenas_fit(
    has_strs: bool,
    words: u32,
    rows: u64,
    out_rec: u64,
    scratch_bytes: usize,
    nthreads: c_int,
    state_out: *mut usize,
    sink_out: *mut usize,
) -> bool {
    let Some((state, sink)) = pin_arenas_fit(
        par_thread_hash_bytes(nthreads),
        has_strs,
        words,
        rows,
        out_rec,
        scratch_bytes,
        nthreads,
    ) else {
        return false;
    };
    // SAFETY: output pointers are valid.
    unsafe {
        *state_out = state;
        *sink_out = sink;
    }
    true
}

/// Computes `arenas_size` check for `run.c` (`sift_rs_par_arenas_size`).
///
/// # Safety
/// `sz` and `state_out` must be valid pointers.
pub(crate) unsafe fn sift_rs_par_arenas_size(
    nthreads: c_int,
    sz: *const CParSizes,
    state_out: *mut usize,
) -> bool {
    // SAFETY: `sz` is valid.
    let s = unsafe { &*sz };
    let Some(state) = par_arenas_state_size(
        par_thread_hash_bytes(nthreads),
        ParArenaSizes {
            scratch: s.scratch,
            work: s.work,
            state_min: s.state_min,
            state_want: s.state_want,
        },
    ) else {
        return false;
    };
    // SAFETY: `state_out` is valid.
    unsafe { *state_out = state };
    true
}

/// Computes `group_sizes` (`sift_rs_par_group_sizes`).
///
/// # Safety
/// `sz` must be a valid writable `CParSizes`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_par_group_sizes(
    nk: u32,
    nsum: u32,
    strs_mask: u64,
    nleaves: c_int,
    topk: u32,
    word_rec_size: u64,
    slot_words: u64,
    groups_est: u32,
    rows: u64,
    nthreads: c_int,
    sz: *mut CParSizes,
) {
    let res = par_group_sizes(
        par_thread_hash_bytes(nthreads),
        nk,
        nsum,
        strs_mask,
        nleaves,
        topk,
        word_rec_size,
        slot_words,
        groups_est,
        rows,
        nthreads,
    );
    // SAFETY: `sz` is valid.
    unsafe { *sz = res.into() };
}

/// Computes `distinct_sizes` (`sift_rs_par_distinct_sizes`).
///
/// # Safety
/// `sz` must be a valid writable `CParSizes`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_par_distinct_sizes(
    kw_raw: u32,
    kstr: bool,
    vstr: bool,
    nsum: u32,
    nmm: u32,
    groups_est: u32,
    rows: u64,
    nthreads: c_int,
    sz: *mut CParSizes,
) {
    let res = par_distinct_sizes(
        par_thread_hash_bytes(nthreads),
        kw_raw,
        kstr,
        vstr,
        nsum,
        nmm,
        groups_est,
        rows,
        nthreads,
    );
    // SAFETY: `sz` is valid.
    unsafe { *sz = res.into() };
}

/// Computes `rows_sizes` (`sift_rs_par_rows_sizes`).
///
/// # Safety
/// `sz` must be a valid writable `CParSizes`.
pub(crate) unsafe fn sift_rs_par_rows_sizes(
    k: u32,
    work_mem_kb: u64,
    nthreads: c_int,
    sz: *mut CParSizes,
) {
    let res = par_rows_sizes(k, work_mem_kb, nthreads, size_of::<*const c_void>());
    // SAFETY: `sz` is valid.
    unsafe { *sz = res.into() };
}

/// Checks affine range across `n` keys (`sift_rs_par_affine_holds`).
///
/// # Safety
/// `key` (and `knulls` if non-null) must have `n` readable entries.
pub(crate) unsafe fn sift_rs_par_affine_holds(
    aff_lo: i64,
    aff_hi: i64,
    key: *const u64,
    knulls: *const u64,
    n: u32,
) -> bool {
    let len = n as usize;
    // SAFETY: `key` (and `knulls` when non-null) cover `len` readable `u64` entries.
    let (ks, kn) = unsafe {
        (
            opt_slice(key, len),
            (!knulls.is_null()).then(|| opt_slice(knulls, len)),
        )
    };
    par_affine_holds(aff_lo, aff_hi, ks, kn)
}
