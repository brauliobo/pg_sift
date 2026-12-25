//! Sift Join Filter (SIP) source wrapper, DSM layout/atomic stats, domain/cost helpers,
//! and batch row cursor replacing `src/agg/{sip_exec,sip_scan}.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::c_host::{sift_host_alloc, sift_host_free};

use sift_abi::agg::SIFT_VEC_WORDS;
const SIFT_SBBF_BLOCK_BYTES: usize = 32;
const SIFT_SIP_HDR_BYTES: usize = 576;
const MAXALIGN: usize = 8;

use sift_abi::pg::DATEOID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;
use sift_abi::pg::UUIDOID;
use sift_abi::pg::VARCHAROID;

/// C-ABI mirror of `SiftSipStats` (`src/agg/sip.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSipStats {
    pub granules_probed: u64,
    pub granules_pruned: u64,
    pub rows_in: u64,
    pub rows_out: u64,
}

/// C-ABI mirror of `SiftSipProbeState` (`src/agg/sip.h`, 80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSipProbeState {
    pub stats: CSiftSipStats,
    pub _rest: [u8; 48],
}

/// C-ABI mirror of `SiftAggBatch` (`src/agg/batch.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggBatch {
    pub n: u16,
    pub _pad: [u8; 6],
    pub col: *const CSiftVec,
    pub ncols: c_int,
    pub _pad2: u32,
    pub mask: *const u64,
    pub tag: *const u64,
    pub _tail: [u8; 8],
}

/// C-ABI mirror of `SiftAggSource` (`src/agg/engine.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggSource {
    pub next: unsafe extern "C" fn(*mut CSiftAggSource, *mut CSiftAggBatch) -> bool,
    pub skip: Option<unsafe extern "C" fn(*mut CSiftAggSource, *const i64, *const bool)>,
    pub fetch: unsafe extern "C" fn(
        *mut CSiftAggSource,
        u64,
        *const i16,
        c_int,
        *mut usize,
        *mut bool,
    ) -> bool,
    pub close: unsafe extern "C" fn(*mut CSiftAggSource),
    pub _tail: [u8; 16],
}

#[repr(C)]
struct CSipSource {
    base: CSiftAggSource,
    inner: *mut CSiftAggSource,
    sip: *const c_void,
    key_slot: c_int,
    stats: *mut CSiftSipStats,
    ps: CSiftSipProbeState,
    mask: [u64; SIFT_VEC_WORDS],
}

const _: () = {
    assert!(core::mem::size_of::<CSiftSipStats>() == 32);
    assert!(core::mem::size_of::<CSiftSipProbeState>() == 80);
    assert!(core::mem::size_of::<CSiftAggBatch>() == 48);
    assert!(core::mem::size_of::<CSiftAggSource>() == 48);
};

use crate::agg_exec_f2_ffi::sip::{
    sift_sip_create, sift_sip_finalize, sift_sip_insert_i64, sift_sip_probe_vec_adapt,
};

/// Starts a SIP filter (`sift_agg_sip_start`).
///
/// # Safety
/// `cxt` must be a valid PostgreSQL `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sip_start(
    cxt: *mut c_void,
    key_type: u32,
    est_ndv: f64,
    max_bytes: u64,
) -> *mut c_void {
    // SAFETY: forwards validated args to `sift_sip_create`.
    unsafe { sift_sip_create(cxt.cast(), key_type, est_ndv.max(1.0) as u64, max_bytes).cast() }
}

/// Inserts a 64-bit integer key into a SIP filter (`sift_agg_sip_add_key`).
///
/// # Safety
/// `sip` must be a valid `SiftSipFilter` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sip_add_key(sip: *mut c_void, key: i64) {
    // SAFETY: forwards validated pointer to `sift_sip_insert_i64`.
    unsafe { sift_sip_insert_i64(sip.cast(), key) };
}

/// Finalizes a SIP filter (`sift_agg_sip_finish`).
///
/// # Safety
/// `sip` must be a valid `SiftSipFilter` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sip_finish(sip: *mut c_void) {
    // SAFETY: forwards validated pointer to `sift_sip_finalize`.
    unsafe { sift_sip_finalize(sip.cast()) };
}

/// Probes a batch mask against a SIP filter (`sift_rs_sip_filter_batch`).
///
/// # Safety
/// `sip`, `ps`, `batch`, and `mask[..32]` must be valid.
pub unsafe extern "C" fn sift_rs_sip_filter_batch(
    sip: *const c_void,
    ps: *mut CSiftSipProbeState,
    batch: *mut CSiftAggBatch,
    key_slot: c_int,
    mask: *mut u64,
    stats: *mut CSiftSipStats,
) -> bool {
    // SAFETY: caller guarantees valid `batch`, `mask`, `ps`.
    let b = unsafe { &mut *batch };
    let words = usize::from(b.n).div_ceil(64);
    // SAFETY: `mask` holds `SIFT_VEC_WORDS` u64s.
    let m = unsafe { core::slice::from_raw_parts_mut(mask, SIFT_VEC_WORDS) };
    m.fill(0);
    if !b.mask.is_null() {
        // SAFETY: `b.mask` holds `words` readable u64s.
        let src = unsafe { core::slice::from_raw_parts(b.mask, words) };
        m[..words].copy_from_slice(src);
    } else {
        for i in 0..usize::from(b.n) {
            m[i / 64] |= 1u64 << (i & 63);
        }
    }
    // SAFETY: `b.col[key_slot]` is valid; `sift_sip_probe_vec_adapt` is pure SIMD/scalar probe.
    let kept = unsafe {
        sift_sip_probe_vec_adapt(
            sip.cast(),
            ps.cast(),
            b.col.add(key_slot as usize).cast(),
            mask,
        )
    };
    if !stats.is_null() {
        // SAFETY: caller guarantees valid `stats` and `ps`.
        unsafe {
            (*stats).rows_in = (*ps).stats.rows_in;
            (*stats).rows_out = (*ps).stats.rows_out;
        }
    }
    if kept == 0 {
        return false;
    }
    b.mask = mask;
    true
}

unsafe extern "C" fn wrap_next(s: *mut CSiftAggSource, out: *mut CSiftAggBatch) -> bool {
    // SAFETY: `s` is the first field of `CSipSource`.
    let w = unsafe { &mut *s.cast::<CSipSource>() };
    // SAFETY: calls inner source `next` (same C vtable call as original C wrapper).
    while unsafe { ((*w.inner).next)(w.inner, out) } {
        // SAFETY: `w` holds valid `sip`, `ps`, `mask`, `stats`.
        if unsafe {
            sift_rs_sip_filter_batch(
                w.sip,
                &mut w.ps,
                out,
                w.key_slot,
                w.mask.as_mut_ptr(),
                w.stats,
            )
        } {
            return true;
        }
    }
    false
}

unsafe extern "C" fn wrap_skip(
    s: *mut CSiftAggSource,
    part_key: *const i64,
    part_nulls: *const bool,
) {
    // SAFETY: `s` is `CSipSource`.
    let inner = unsafe { (*s.cast::<CSipSource>()).inner };
    // SAFETY: calls optional `skip` vtable hook on `inner`.
    if let Some(f) = unsafe { (*inner).skip } {
        // SAFETY: forwards validated pointers.
        unsafe { f(inner, part_key, part_nulls) };
    }
}

unsafe extern "C" fn wrap_fetch(
    s: *mut CSiftAggSource,
    tag: u64,
    attnos: *const i16,
    n: c_int,
    values: *mut usize,
    isnull: *mut bool,
) -> bool {
    // SAFETY: `s` is `CSipSource`.
    let inner = unsafe { (*s.cast::<CSipSource>()).inner };
    // SAFETY: forwards validated fetch call to `inner`.
    unsafe { ((*inner).fetch)(inner, tag, attnos, n, values, isnull) }
}

unsafe extern "C" fn wrap_close(s: *mut CSiftAggSource) {
    // SAFETY: `s` is `CSipSource`.
    let inner = unsafe { (*s.cast::<CSipSource>()).inner };
    // SAFETY: closes inner source and frees `CSipSource`.
    unsafe {
        ((*inner).close)(inner);
        sift_host_free(s.cast::<c_void>());
    }
}

/// Wraps an inner `SiftAggSource` with adaptive SIP batch probing (`sift_rs_agg_sip_wrap`).
///
/// # Safety
/// `cxt`, `inner`, `sip`, `out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_agg_sip_wrap(
    cxt: *mut HostMemCtx,
    inner: *mut CSiftAggSource,
    sip: *const c_void,
    key_slot: c_int,
    stats: *mut CSiftSipStats,
    out: *mut *mut CSiftAggSource,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates zeroed `CSipSource` in `cxt` under `SIFT_HOST_TRY`.
    let raw = unsafe {
        sift_host_alloc(
            cxt,
            ptr::null_mut(),
            core::mem::size_of::<CSipSource>(),
            8,
            true,
            err,
        )
    };
    if raw.is_null() {
        return SiftStatus::ErrOom;
    }
    // SAFETY: `raw` is freshly zeroed and aligned for `CSipSource`.
    let w = unsafe { &mut *raw.cast::<CSipSource>() };
    w.base = CSiftAggSource {
        next: wrap_next,
        skip: Some(wrap_skip),
        fetch: wrap_fetch,
        close: wrap_close,
        _tail: [0; 16],
    };
    w.inner = inner;
    w.sip = sip;
    w.key_slot = key_slot;
    w.stats = stats;
    // SAFETY: caller guarantees `out` is writable.
    unsafe { *out = &raw mut w.base };
    SiftStatus::Ok
}

/// Finds next active row in `batch` starting at `*pos`, returning row index or `-1`.
///
/// # Safety
/// `pos` and `mask` (when non-null) must be valid.
pub unsafe extern "C" fn sift_rs_sip_next_active_row(
    n: u16,
    mask: *const u64,
    pos: *mut u16,
) -> c_int {
    // SAFETY: caller guarantees `pos` is writable.
    let p = unsafe { &mut *pos };
    while *p < n {
        let cand = usize::from(*p);
        *p += 1;
        // SAFETY: `mask` covers `n` bits when non-null.
        if mask.is_null() || unsafe { ((*mask.add(cand / 64) >> (cand & 63)) & 1) != 0 } {
            return cand as c_int;
        }
    }
    -1
}

#[inline]
const fn typealign(align: usize, val: usize) -> usize {
    (val + (align - 1)) & !(align - 1)
}

/// Computes aligned DSM segment layout for parallel SIP scan (`SipParDSM`).
///
/// # Safety
/// All output pointers must be writable.
pub unsafe extern "C" fn sift_rs_sip_dsm_layout(
    dsm_hdr_sz: usize,
    n_blocks: u32,
    nrefs: u32,
    ref_bytes: u32,
    nstaged: u32,
    sip_off_out: *mut usize,
    sip_sz_out: *mut usize,
    refs_off_out: *mut usize,
    staged_off_out: *mut usize,
) -> usize {
    let sip_off = typealign(SIFT_SBBF_BLOCK_BYTES, dsm_hdr_sz);
    let sip_sz = SIFT_SIP_HDR_BYTES + (n_blocks as usize) * SIFT_SBBF_BLOCK_BYTES;
    let refs_off = typealign(MAXALIGN, sip_off + sip_sz);
    let refs_sz = (nrefs as usize) * (ref_bytes as usize);
    let staged_off = typealign(MAXALIGN, refs_off + refs_sz);
    let staged_sz = (nstaged as usize) * core::mem::size_of::<u64>();
    // SAFETY: caller provides writable output pointers.
    unsafe {
        *sip_off_out = sip_off;
        *sip_sz_out = sip_sz;
        *refs_off_out = refs_off;
        *staged_off_out = staged_off;
    }
    typealign(MAXALIGN, staged_off + staged_sz)
}

/// Atomically flushes local worker `SiftSipStats` into DSM counters.
///
/// # Safety
/// `dsm_counters` must point to 4 contiguous `u64` atomic counters; `local` must be valid.
pub unsafe extern "C" fn sift_rs_sip_flush_stats(
    dsm_counters: *mut u64,
    local: *const CSiftSipStats,
) {
    // SAFETY: `dsm_counters` points to 4 aligned `u64` fields in shared memory.
    let atomics = unsafe { core::slice::from_raw_parts(dsm_counters.cast::<AtomicU64>(), 4) };
    // SAFETY: caller guarantees valid `local`.
    let st = unsafe { &*local };
    atomics[0].fetch_add(st.granules_probed, Ordering::Relaxed);
    atomics[1].fetch_add(st.granules_pruned, Ordering::Relaxed);
    atomics[2].fetch_add(st.rows_in, Ordering::Relaxed);
    atomics[3].fetch_add(st.rows_out, Ordering::Relaxed);
}

/// Atomically loads aggregated `SiftSipStats` from DSM counters.
///
/// # Safety
/// `dsm_counters` must point to 4 contiguous `u64` atomic counters; `out` must be writable.
pub unsafe extern "C" fn sift_rs_sip_load_totals(
    dsm_counters: *const u64,
    out: *mut CSiftSipStats,
) {
    // SAFETY: `dsm_counters` points to 4 aligned `u64` fields in shared memory.
    let atomics = unsafe { core::slice::from_raw_parts(dsm_counters.cast::<AtomicU64>(), 4) };
    // SAFETY: caller guarantees `out` is writable.
    let dst = unsafe { &mut *out };
    dst.granules_probed = atomics[0].load(Ordering::Acquire);
    dst.granules_pruned = atomics[1].load(Ordering::Acquire);
    dst.rows_in = atomics[2].load(Ordering::Acquire);
    dst.rows_out = atomics[3].load(Ordering::Acquire);
}

/// Checks whether two key OIDs share a SIP-compatible hash domain (`same_domain`).
pub extern "C" fn sift_rs_sip_same_domain(a: u32, b: u32, bytes_eq: bool) -> bool {
    let ints = matches!(a, INT2OID | INT4OID | INT8OID) && matches!(b, INT2OID | INT4OID | INT8OID);
    let texts = matches!(a, TEXTOID | VARCHAROID) && matches!(b, TEXTOID | VARCHAROID);
    ints || (texts && bytes_eq)
        || (a == b && matches!(a, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID | UUIDOID))
}

/// Computes `kept_share` fraction for SIP join selectivity.
///
/// # Safety
/// `top_excess_out`, when non-null, must point to a valid writable `f64`.
pub unsafe extern "C" fn sift_rs_sip_kept_share(
    dim_tuples: f64,
    keys: f64,
    kept: f64,
    mut osel: f64,
    has_others: bool,
    top_excess_out: *mut f64,
) -> f64 {
    let k = keys.max(1.0);
    let per_key = (dim_tuples / k).max(1.0);
    if has_others && osel > 0.0 && dim_tuples > 0.0 {
        osel = osel.max(1.0 / dim_tuples.max(1.0));
    }
    let share = if osel >= 1.0 {
        1.0
    } else {
        -(per_key * (-osel).ln_1p()).exp_m1()
    };
    if !top_excess_out.is_null() {
        // SAFETY: caller provides writable `top_excess_out` (returns `share` for excess lookup).
        unsafe { *top_excess_out = share };
    }
    kept * share
}

/// Computes parallel divisor for partial SIP path cost estimation.
pub extern "C" fn sift_rs_sip_par_div(nworkers: c_int, leader_participation: bool) -> f64 {
    let nw = f64::from(nworkers);
    let lp = if leader_participation { 1.0 } else { 0.0 };
    1.0 + 0.5 * (nw + (1.0 - 0.3 * nw).max(0.0) * lp - 1.0)
}
