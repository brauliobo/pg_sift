//! Format 1 scope metapage floor and precheck sampling
//! (`src/col/f1/scope/{floor,sample}.c` cutover).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::flip1_bm25::SiftSegEntry;
use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_FORMAT_PRESENCE, SIFT_SCOPE_JOURNALS, SIFT_SEG_IMMUTABLE, SIFT_SEG_SCOPE,
    SiftConnStampC, sift_r3_mcxt_create, sift_r3_mcxt_current, sift_r3_mcxt_delete,
    sift_r3_mcxt_switch,
};
use crate::r3_f1_bm_ffi::scope::SiftScopeStampsC;
use crate::r3_f1_bm_ffi::scope::fill::{
    SiftScopeFillHeadC, sift_rs_scope_fill_begin, sift_rs_scope_fill_end,
    sift_rs_scope_fill_expand, sift_scope_fill_stamps, sift_scope_stamp_older,
};
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_open_impl, sift_r3_dir_segs};

const SCOPE_SAMPLE_MIN_BLOCKS: u32 = 2048;
const SCOPE_SAMPLE_RUNS: usize = 32;
const SCOPE_SAMPLE_RUN_BLOCKS: u32 = 8;
const SCOPE_SAMPLE_SIGMAS: f64 = 3.5;
const SCOPE_SAMPLE_SEED: u64 = 42;

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static sift_test_scope_sample_blocks: c_int;

    fn sift_r3_meta_floor_get(meta: *const c_void, scope: c_int, out: *mut SiftConnStampC);
    fn sift_r3_meta_floor_put(meta: *mut c_void, scope: c_int, stamp: *const SiftConnStampC);
    fn sift_r3_dir_read_full(
        index: *mut c_void,
        dir_out: *mut *mut c_void,
        meta_out: *mut *const c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_dir_segs_raw(dir: *const c_void, nsegs_out: *mut c_int) -> *const SiftSegEntry;
    fn sift_r3_scope_dir_update_lower(
        index: *mut c_void,
        mine: *const SiftScopeStampsC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_dir_update_put(
        index: *mut c_void,
        fs: *const SiftScopeStampsC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_carry_info(
        index: *mut c_void,
        n_out: *mut c_int,
        nj_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_precheck_info(
        heap: *mut c_void,
        index: *mut c_void,
        n_out: *mut c_int,
        nblocks_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_precheck_minor_err(index: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_scope_sample_open(
        heap: *mut c_void,
        snap_out: *mut *mut c_void,
        slot_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_sample_close(
        snap: *mut c_void,
        slot: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_sample_run(
        fill: *mut SiftScopeFillHeadC,
        scope: c_int,
        heap: *mut c_void,
        index: *mut c_void,
        snap: *mut c_void,
        slot: *mut c_void,
        start: u32,
        nblocks: u32,
        fk: *mut *mut i64,
        nulls: *mut *mut u64,
        cap: *mut u32,
        nrows_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_sample_check_refuse(
        index: *mut c_void,
        scope: c_int,
        ratio: f64,
        se: f64,
        sigmas: f64,
        rows: f64,
        n: c_int,
        run_blocks: u32,
        nblocks: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_pg_prng_seed(state: *mut u64, seed: u64);
    fn sift_r3_pg_prng_range(state: *mut u64, lo: u64, hi: u64) -> u64;
}

fn has_entities(segs: &[SiftSegEntry]) -> bool {
    segs.iter()
        .any(|e| e.kind == SIFT_SEG_IMMUTABLE && (e.flags & SIFT_SEG_SCOPE) == 0)
}

unsafe fn lowered(
    meta: *const c_void,
    entities: bool,
    mine: &SiftScopeStampsC,
    s: usize,
) -> ([SiftConnStampC; SIFT_SCOPE_JOURNALS], bool) {
    let mut now = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_meta_floor_get`.
    unsafe { sift_r3_meta_floor_get(meta, s as c_int, now.as_mut_ptr()) };
    let mut out = now;
    let nj = mine.nj[s] as usize;
    if !entities {
        out[..nj].copy_from_slice(&mine.stamp[s][..nj]);
    } else if now[0].lineage != 0 {
        for j in 0..nj {
            out[j] = sift_scope_stamp_older(now[j], mine.stamp[s][j]);
        }
    }
    let changed = out != now;
    (out, changed)
}

/// Pure C-ABI export for `sift_scope_floor_get`.
///
/// # Safety
/// `meta` and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_floor_get(
    meta: *const c_void,
    scope: c_int,
    out: *mut SiftConnStampC,
) {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_meta_floor_get`.
    unsafe { sift_r3_meta_floor_get(meta, scope, out) };
}

/// Callback body for `sift_scope_floor_lower`'s directory update.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_floor_lower_cb(
    meta: *mut c_void,
    dir: *const c_void,
    mine: *const SiftScopeStampsC,
) {
    let mut nsegs: c_int = 0;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_dir_segs_raw`.
    let segs_ptr = unsafe { sift_r3_dir_segs_raw(dir, &mut nsegs) };
    let segs = if nsegs <= 0 {
        &[][..]
    } else {
        // SAFETY: `segs_ptr` is valid and readable for the slice length.
        unsafe { core::slice::from_raw_parts(segs_ptr, nsegs as usize) }
    };
    let entities = has_entities(segs);
    // SAFETY: `mine` is valid and properly aligned per caller contract.
    let mr = unsafe { &*mine };
    for s in 0..(mr.n as usize) {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `lowered`.
        let (next, _) = unsafe { lowered(meta, entities, mr, s) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_meta_floor_put`.
        unsafe { sift_r3_meta_floor_put(meta, s as c_int, next.as_ptr()) };
    }
}

/// Callback body for `sift_scope_floor_after_build`'s directory update.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_floor_put_cb(
    meta: *mut c_void,
    fs: *const SiftScopeStampsC,
) {
    // SAFETY: `fs` is valid and properly aligned per caller contract.
    let fr = unsafe { &*fs };
    for s in 0..(fr.n as usize) {
        let mut next = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
        let nj = fr.nj[s] as usize;
        next[..nj].copy_from_slice(&fr.stamp[s][..nj]);
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_meta_floor_put`.
        unsafe { sift_r3_meta_floor_put(meta, s as c_int, next.as_ptr()) };
    }
}

/// FFI entrypoint for `sift_scope_floor_lower`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_floor_lower(
    index: *mut c_void,
    mine: *const SiftScopeStampsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut dir: *mut c_void = ptr::null_mut();
        let mut meta: *const c_void = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_dir_read_full`.
            unsafe { sift_r3_dir_read_full(index, &mut dir, &mut meta, eb) }
        })?;
        let mut nsegs: c_int = 0;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_dir_segs`.
        let segs_ptr = unsafe { sift_r3_dir_segs(dir, &mut nsegs) };
        let segs = if nsegs <= 0 {
            &[][..]
        } else {
            // SAFETY: `segs_ptr` is valid and readable for the slice length.
            unsafe { core::slice::from_raw_parts(segs_ptr, nsegs as usize) }
        };
        let entities = has_entities(segs);
        // SAFETY: `mine` is valid and properly aligned per caller contract.
        let mr = unsafe { &*mine };
        let mut change = false;
        for s in 0..(mr.n as usize) {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `lowered`.
            change |= unsafe { lowered(meta, entities, mr, s).1 };
        }
        // SAFETY: `dir` is a valid snapshot returned by `sift_r3_dir_read_full`.
        unsafe { crate::r3_aex_ffi::sift_dir_free(dir) };
        if change {
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_dir_update_lower`.
                unsafe { sift_r3_scope_dir_update_lower(index, mine, eb) }
            })?;
        }
        Ok(())
    })
}

/// Pure C-ABI export for `sift_scope_floor_raise`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_floor_raise(
    meta: *mut c_void,
    dir: *const c_void,
    mine: *const SiftScopeStampsC,
    ents: *const u64,
    nents: c_int,
) {
    let mut nsegs: c_int = 0;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_dir_segs_raw`.
    let segs_ptr = unsafe { sift_r3_dir_segs_raw(dir, &mut nsegs) };
    let segs = if nsegs <= 0 {
        &[][..]
    } else {
        // SAFETY: `segs_ptr` is valid and readable for the slice length.
        unsafe { core::slice::from_raw_parts(segs_ptr, nsegs as usize) }
    };
    let ent_sl = if nents <= 0 {
        &[][..]
    } else {
        // SAFETY: `ents` is valid and readable for the slice length.
        unsafe { core::slice::from_raw_parts(ents, nents as usize) }
    };
    for e in segs {
        if e.kind != SIFT_SEG_IMMUTABLE || (e.flags & SIFT_SEG_SCOPE) != 0 {
            continue;
        }
        if !ent_sl.contains(&e.seg_gen) {
            return;
        }
    }
    // SAFETY: `mine` is valid and properly aligned per caller contract.
    let mr = unsafe { &*mine };
    for s in 0..(mr.n as usize) {
        let mut next = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
        let nj = mr.nj[s] as usize;
        next[..nj].copy_from_slice(&mr.stamp[s][..nj]);
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_meta_floor_put`.
        unsafe { sift_r3_meta_floor_put(meta, s as c_int, next.as_ptr()) };
    }
}

pub(crate) unsafe fn create_temp_mcxt(
    name: &'static core::ffi::CStr,
) -> Result<*mut HostMemCtx, SiftError> {
    // SAFETY: creates a child AllocSet under CurrentMemoryContext.
    let cur = unsafe { sift_r3_mcxt_current() };
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: `cur` and `name` are valid.
        unsafe { sift_r3_mcxt_create(cur, name.as_ptr(), false, &mut cx, eb) }
    })?;
    Ok(cx)
}

pub(crate) fn with_switched_mcxt<T>(
    name: &'static core::ffi::CStr,
    f: impl FnOnce(*mut HostMemCtx) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    // SAFETY: creates, switches to, and deletes a temporary memory context.
    let cx = unsafe { create_temp_mcxt(name)? };
    // SAFETY: switches into `cx` and restores `old` unconditionally.
    let old = unsafe { sift_r3_mcxt_switch(cx) };
    let res = f(cx);
    // SAFETY: restores previous context and deletes `cx`.
    unsafe {
        sift_r3_mcxt_switch(old);
        let mut eb = SiftErrBuf::zeroed();
        let _ = sift_r3_mcxt_delete(cx, &mut eb);
    }
    res
}

/// FFI entrypoint for `sift_scope_floor_after_build`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_floor_after_build(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        with_switched_mcxt(c"sift_col scope floor", |cx| {
            let mut dir: *mut c_void = ptr::null_mut();
            let mut meta: *const c_void = ptr::null();
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_dir_read_full`.
                unsafe { sift_r3_dir_read_full(index, &mut dir, &mut meta, eb) }
            })?;
            let mut fs = SiftScopeStampsC::default();
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_carry_info`.
                unsafe { sift_r3_scope_carry_info(index, &mut fs.n, fs.nj.as_mut_ptr(), eb) }
            })?;
            let mut nsegs: c_int = 0;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_dir_segs`.
            let segs_ptr = unsafe { sift_r3_dir_segs(dir, &mut nsegs) };
            let segs = if nsegs <= 0 {
                &[][..]
            } else {
                // SAFETY: `segs_ptr` is valid and readable for the slice length.
                unsafe { core::slice::from_raw_parts(segs_ptr, nsegs as usize) }
            };
            if !has_entities(segs) {
                let mut f: *mut SiftScopeFillHeadC = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_scope_fill_begin`.
                    unsafe { sift_rs_scope_fill_begin(index, cx, 0, &mut f, eb) }
                })?;
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_scope_fill_stamps`.
                unsafe { sift_scope_fill_stamps(f, &mut fs) };
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_scope_fill_end`.
                crate::guard::host_try(|eb| unsafe { sift_rs_scope_fill_end(f, eb) })?;
            }
            let mut first = true;
            for e in segs {
                if e.kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_open_impl`.
                let seg = unsafe { cseg_open_impl(index, e, cx)? };
                // SAFETY: `seg` is valid and properly aligned per caller contract.
                let sr = unsafe { &*seg };
                for s in 0..(fs.n as usize) {
                    for j in 0..(fs.nj[s] as usize) {
                        let st = if (s as c_int) < sr.nscope && sr.scope_journals[s] == fs.nj[s] {
                            sr.scope[s][j]
                        } else {
                            SiftConnStampC::default()
                        };
                        fs.stamp[s][j] = if first {
                            st
                        } else {
                            sift_scope_stamp_older(fs.stamp[s][j], st)
                        };
                    }
                }
                first = false;
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_close_impl`.
                unsafe { cseg_close_impl(seg)? };
            }
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_dir_update_put`.
                unsafe { sift_r3_scope_dir_update_put(index, &fs, eb) }
            })
        })
    })
}

/// FFI entrypoint for `sift_scope_precheck`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_precheck(
    heap: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut nscopes: c_int = 0;
        let mut nblocks = 0u32;
        let mut eb = SiftErrBuf::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_precheck_info`.
            unsafe { sift_r3_scope_precheck_info(heap, index, &mut nscopes, &mut nblocks, eb) }
        })?;
        if nscopes == 0 {
            return Ok(());
        }
        if crate::r3_f1_bm_ffi::root::am::sift_col_format_minor
            .load(core::sync::atomic::Ordering::Relaxed)
            < i32::from(SIFT_COL_FORMAT_PRESENCE)
        {
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_precheck_minor_err`.
                unsafe { sift_r3_scope_precheck_minor_err(index, eb) }
            })?;
        }
        #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
        let mut min_blocks = SCOPE_SAMPLE_MIN_BLOCKS;
        #[cfg(feature = "testing")]
        {
            // SAFETY: `sift_test_scope_sample_blocks` is a single-threaded PostgreSQL backend global.
            let tb = unsafe { sift_test_scope_sample_blocks };
            if tb > 0 {
                min_blocks = tb as u32;
            }
        }
        if nblocks < min_blocks {
            return Ok(());
        }
        // SAFETY: creates temporary context for scope sampling.
        let cx = unsafe { create_temp_mcxt(c"sift scope sample")? };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_switch`.
        let old = unsafe { sift_r3_mcxt_switch(cx) };
        let res = (|| -> Result<(), SiftError> {
            let mut fill: *mut SiftScopeFillHeadC = ptr::null_mut();
            let sample_rows = (SCOPE_SAMPLE_RUNS as u64) * u64::from(SCOPE_SAMPLE_RUN_BLOCKS) * 200;
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_scope_fill_begin`.
                unsafe { sift_rs_scope_fill_begin(index, cx, sample_rows, &mut fill, eb) }
            })?;
            let mut snap: *mut c_void = ptr::null_mut();
            let mut slot: *mut c_void = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_sample_open`.
                unsafe { sift_r3_scope_sample_open(heap, &mut snap, &mut slot, eb) }
            })?;
            let mut fk: *mut i64 = ptr::null_mut();
            let mut nulls: *mut u64 = ptr::null_mut();
            let mut row: *mut u32 = ptr::null_mut();
            let mut key: *mut i64 = ptr::null_mut();
            let mut fkcap = 0u32;
            let mut rowcap = 0u32;
            let run_res = (|| -> Result<(), SiftError> {
                for s in 0..(nscopes as usize) {
                    let mut prng = [0u64; 2];
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_pg_prng_seed`.
                    unsafe { sift_r3_pg_prng_seed(prng.as_mut_ptr(), SCOPE_SAMPLE_SEED) };
                    let mut runs = [(0u32, 0u32); SCOPE_SAMPLE_RUNS];
                    let mut n = 0usize;
                    let mut rows_sum = 0.0f64;
                    let mut entries_sum = 0.0f64;
                    for _ in 0..SCOPE_SAMPLE_RUNS {
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_pg_prng_range`.
                        let start = unsafe {
                            sift_r3_pg_prng_range(
                                prng.as_mut_ptr(),
                                0,
                                u64::from(nblocks - SCOPE_SAMPLE_RUN_BLOCKS),
                            )
                        } as u32;
                        let mut nrows = 0u32;
                        crate::guard::host_try(|eb| {
                            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_sample_run`.
                            unsafe {
                                sift_r3_scope_sample_run(
                                    fill,
                                    s as c_int,
                                    heap,
                                    index,
                                    snap,
                                    slot,
                                    start,
                                    SCOPE_SAMPLE_RUN_BLOCKS,
                                    &mut fk,
                                    &mut nulls,
                                    &mut fkcap,
                                    &mut nrows,
                                    eb,
                                )
                            }
                        })?;
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_host_check_interrupts`.
                        crate::guard::host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
                        if nrows == 0 {
                            continue;
                        }
                        let mut ent = 0u32;
                        crate::guard::host_try(|eb| {
                            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_scope_fill_expand`.
                            unsafe {
                                sift_rs_scope_fill_expand(
                                    fill,
                                    s as c_int,
                                    fk,
                                    nulls,
                                    nrows,
                                    &mut row,
                                    &mut key,
                                    &mut rowcap,
                                    &mut ent,
                                    eb,
                                )
                            }
                        })?;
                        runs[n] = (nrows, ent);
                        rows_sum += f64::from(nrows);
                        entries_sum += f64::from(ent);
                        n += 1;
                    }
                    if n < SCOPE_SAMPLE_RUNS / 2 {
                        continue;
                    }
                    let ratio = entries_sum / rows_sum;
                    let mut resid = 0.0f64;
                    for &(rn, en) in &runs[..n] {
                        let diff = f64::from(en) - ratio * f64::from(rn);
                        resid += diff * diff;
                    }
                    let nf = n as f64;
                    let se = (resid / (nf * (nf - 1.0))).sqrt() / (rows_sum / nf);
                    crate::guard::host_try(|eb| {
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_sample_check_refuse`.
                        unsafe {
                            sift_r3_scope_sample_check_refuse(
                                index,
                                s as c_int,
                                ratio,
                                se,
                                SCOPE_SAMPLE_SIGMAS,
                                rows_sum,
                                n as c_int,
                                SCOPE_SAMPLE_RUN_BLOCKS,
                                nblocks,
                                eb,
                            )
                        }
                    })?;
                }
                Ok(())
            })();
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_sample_close`.
            let _ = unsafe { sift_r3_scope_sample_close(snap, slot, &mut eb) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_scope_fill_end`.
            let _ = unsafe { sift_rs_scope_fill_end(fill, &mut eb) };
            run_res
        })();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_switch`.
        unsafe { sift_r3_mcxt_switch(old) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_delete`.
        let _ = unsafe { sift_r3_mcxt_delete(cx, &mut eb) };
        res
    })
}
