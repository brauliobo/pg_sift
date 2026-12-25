//! Rust orchestration for Format 1 segment merge, promotion, scope refill, roll merge,
//! view open, and merge-pick loops (`f1_pg_merge.c`, `f1_pg_merge_ext.c`, `f1_pg_maint.c`).

use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::col::SIFT_COLS_INT;
use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_SEG_IMMUTABLE};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::ffi_guard;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::sift_cbatch_create;
use crate::flip2_f1::order_bound::sift_colk_unit_rows;
use crate::flip2_f1::pagg_build::sift_cpagg_spec_keep;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::flip7_core_root::range::{SiftBound, sift_bound_clear, sift_bound_pack};
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    sift_cpg_mcxt_create, sift_cpg_mcxt_switch, sift_cpg_mem_assert, sift_cpg_store_new_gen,
    sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset,
};
use crate::r3_f1_bm_ffi::abi::{
    SIFT_CPOINT_BUILD_ROWS, SIFT_SCOPE_JOURNALS, SIFT_SCOPE_MAX, SiftConnStampC,
};
use crate::r3_f1_bm_ffi::maint::merge::{sift_rs_col_view_key_overlap, sift_rs_col_view_overlays};
use crate::r3_f1_bm_ffi::maint::orch::sift_rs_maint_view_match_parts;
use crate::r3_f1_bm_ffi::maint::pick::SbSpansC;
use crate::r3_f1_bm_ffi::maint::pick_orch::{RewriteViewC, RollStepC, sift_rs_maint_seg_key_range};
use crate::r3_f1_bm_ffi::maint::{
    maint_after_build, maint_part_kb, sift_rs_maint_is_partition, sift_rs_maint_part_count,
    sift_rs_maint_part_kb_for,
};
use crate::r3_f1_bm_ffi::order::sift_rs_colk_write;
use crate::r3_f1_bm_ffi::order::sort::{
    sift_rs_colsort_put_scoped, sift_rs_colsort_sample_put_scoped,
};
use crate::r3_f1_bm_ffi::root::verify_orch::SiftDirPartC;
use crate::r3_f1_bm_ffi::scope::fill::sift_scope_cut;
use crate::r3_f1_bm_ffi::scope::fill_expand::sift_rs_scope_fill_expand;
use crate::r3_f1_bm_ffi::seg::maint_ffi::sift_rs_cseg_decode_unit;
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{sift_rs_cseg_live_rows, sift_rs_cseg_open};
use crate::r3_f1_bm_ffi::seg::zone_prune::sift_rs_cseg_kinds_exact;
use crate::r3_f1_bm_ffi::seg::{SiftColSegmentC, with_open_seg};
use crate::r3_f1_bm_ffi::seg_write::begin::sift_rs_colw_begin;
use crate::r3_f1_bm_ffi::seg_write::finish::sift_rs_colw_finish;
use crate::r3_f1_bm_ffi::seg_write::types::{
    ColSegWriter, sift_colw_held, sift_colw_rows, sift_colw_set_index_rows,
};
use crate::r3_f1_bm_ffi::seg_write::{
    sift_rs_colw_set_fill, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg,
};

const SIFT_SEG_DIRTY: u16 = 0x0001;
const SIFT_SEG_SCOPE: u16 = 0x0008;
const SIFT_SEG_VERS: u16 = 0x0400;
const SIFT_SEG_UNIT: u16 = 0x8000;
const SIFT_SLICE_SLACK_PCT: c_int = 12;
const SIFT_COL_CUT_MAX: usize = 4;
const SCOPE_RUN_SLICE: u32 = 1024;

#[inline]
fn cgord_free_cap(is_str: bool) -> u64 {
    if is_str { 64_000 } else { 1_000_000 }
}

/// Rust implementation of `maint_set_unordered`.
///
/// # Safety
/// `spec` and `schema` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_set_unordered(
    spec: *mut SiftCPaggSpecC,
    schema: *const SiftColSchema,
    overlay_rows: u64,
    index_rows: u64,
) {
    let (sp, sc) = unsafe { (&mut *spec, &*schema) };
    let mut cap = u64::MAX;
    let ncols = sc.ncols.max(0) as usize;
    for c in 0..ncols {
        if sp.gorder[c] {
            let is_str = unsafe { (*sc.cols.add(c)).store } != SIFT_COLS_INT;
            cap = cap.min(cgord_free_cap(is_str));
        }
    }
    sp.unordered = sp.lean
        && sp.gorderauto
        && overlay_rows.saturating_mul(10) <= index_rows
        && overlay_rows <= cap;
}

/// Rust implementation of `maint_use_partitions` (sums immutable segment bytes and sets `maint_part_kb`).
///
/// # Safety
/// `segs[..nsegs]` must be readable when `nsegs > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_use_partitions(
    segs: *const SiftSegEntry,
    nsegs: c_int,
    vac_cap: u64,
    vac_limit_mb: c_int,
    maint_mem_bytes: usize,
) {
    let mut bytes = 0u64;
    for i in 0..(nsegs.max(0) as usize) {
        let e = unsafe { &*segs.add(i) };
        if e.kind == SIFT_SEG_IMMUTABLE {
            bytes += e.bytes;
        }
    }
    let kb = unsafe { sift_rs_maint_part_kb_for(bytes, vac_cap, vac_limit_mb, maint_mem_bytes) };
    maint_part_kb.store(kb, Ordering::Relaxed);
}

/// Rust implementation of `maint_out_full`.
///
/// # Safety
/// `w` must be a valid `ColSegWriter` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_out_full(
    w: *mut ColSegWriter,
    budget: usize,
    held: usize,
    done: u64,
    live: u64,
    open: bool,
) -> bool {
    let r = unsafe { sift_colw_rows(w) };
    if r >= SIFT_CPOINT_BUILD_ROWS {
        return true;
    }
    let w_held = unsafe { sift_colw_held(w) } as u64;
    let target = budget.saturating_sub(held.min(budget / 2)) as u64;
    let near = crate::flip2_f1::order_bound::sift_colk_cut_near(
        w_held,
        target,
        SIFT_SLICE_SLACK_PCT as u32,
        open,
    );
    near && (live as i64 - (done + r) as i64) * 100 > (r as i64) * i64::from(SIFT_SLICE_SLACK_PCT)
}

#[inline]
fn is_ov(e: &SiftSegEntry) -> bool {
    e.kind == SIFT_SEG_IMMUTABLE
        && (e.flags & (SIFT_SEG_SCOPE | SIFT_SEG_UNIT)) == 0
        && !unsafe { sift_rs_maint_is_partition(e) }
}

/// Rust implementation of the overlay run picker inside `maint_pick_merge`.
///
/// # Safety
/// `ents[..m]` and `sel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_pick_ov_runs(
    ents: *const SiftSegEntry,
    m: c_int,
    fanin: c_int,
    merge_entries_limit: c_int,
    pol: *const c_void,
    same_tier_cb: unsafe extern "C" fn(*const c_void, *const SiftSegEntry, c_int) -> bool,
    sel: *mut SiftSegEntry,
) -> c_int {
    let m_u = m.max(0) as usize;
    let fi = fanin.max(1) as usize;
    let mut nover = 0usize;
    for i in 0..m_u {
        if is_ov(unsafe { &*ents.add(i) }) {
            nover += 1;
        }
    }
    let mut longest = 0usize;
    let mut lat = 0usize;
    let mut s = 0usize;
    while s < m_u {
        let mut end = s;
        while end < m_u && is_ov(unsafe { &*ents.add(end) }) {
            end += 1;
        }
        if end - s > longest {
            longest = end - s;
            lat = s;
        }
        let mut i = s;
        while i + fi <= end {
            if unsafe { same_tier_cb(pol, ents.add(i), fi as c_int) } {
                let mut kk = fi;
                while kk < 2 * fi
                    && i + kk < end
                    && unsafe { same_tier_cb(pol, ents.add(i), (kk + 1) as c_int) }
                {
                    kk += 1;
                }
                unsafe { ptr::copy_nonoverlapping(ents.add(i), sel, kk) };
                return kk as c_int;
            }
            i += 1;
        }
        s = end + 1;
    }
    if longest >= 2 && (nover as c_int) > merge_entries_limit {
        let n = longest.min(fi);
        unsafe { ptr::copy_nonoverlapping(ents.add(lat), sel, n) };
        return n as c_int;
    }
    0
}

/// Rust implementation of the force-merge minimum partition check in `maint_pick_merge`.
///
/// # Safety
/// `sel[..n]` must be readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_force_min_ok(
    index: *mut c_void,
    sel: *const SiftSegEntry,
    n: c_int,
    cut: u64,
    kc: bool,
    mostly_dead_cb: unsafe extern "C" fn(*mut c_void, *const SiftSegEntry) -> bool,
) -> bool {
    if cut == 0 || n <= 0 {
        return false;
    }
    let mut bytes = 0u64;
    let mut rows = 0u64;
    for i in 0..(n as usize) {
        let e = unsafe { &*sel.add(i) };
        if e.bytes < cut / 2
            || e.bytes > (cut / 2) * 3
            || (e.flags & (SIFT_SEG_DIRTY | SIFT_SEG_VERS)) != 0
            || unsafe { mostly_dead_cb(index, e) }
        {
            return false;
        }
        bytes += e.bytes;
        rows += e.ndocs;
    }
    let need = unsafe { sift_rs_maint_part_count(bytes, cut, kc) }
        .max(rows.div_ceil(SIFT_CPOINT_BUILD_ROWS));
    (n as u64) <= need
}

/// Rust implementation of partition lower-bound packing in `sift_col_merge_switch`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_switch_bounds(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    out: *const SiftSegEntry,
    pf: c_int,
    pn: c_int,
    lo0: *const SiftBound,
    known: *const [u8; SIFT_BOUND_BYTES],
    lo_out: *mut [u8; SIFT_BOUND_BYTES],
    bound_cb: unsafe extern "C" fn(
        *mut SiftColSegmentC,
        bool,
        *mut SiftBound,
        *mut bool,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if pn <= 0 {
            return Ok(());
        }
        let mut em = MaybeUninit::<SiftBound>::zeroed();
        unsafe { sift_bound_clear(em.as_mut_ptr()) };
        let b0 = if lo0.is_null() { em.as_ptr() } else { lo0 };
        unsafe { sift_bound_pack(b0, (*lo_out).as_mut_ptr()) };
        let kn = if known.is_null() {
            ptr::null()
        } else {
            unsafe { known.add(pf as usize) }
        };
        for j in 1..(pn as usize) {
            if !kn.is_null() {
                unsafe { *lo_out.add(j) = *kn.add(j) };
                continue;
            }
            let ent = unsafe { out.add(pf as usize + j) };
            let mut b = MaybeUninit::<SiftBound>::zeroed();
            let mut ok = false;
            unsafe {
                with_open_seg(index, ent, mcxt, |seg| {
                    host_try(|eb| bound_cb(seg, false, b.as_mut_ptr(), &mut ok, eb))
                })?;
            }
            if !ok {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Segment {} is a partition of the key and holds no row.",
                        unsafe { (*ent).seg_gen }
                    ),
                    detail: String::new(),
                });
            }
            unsafe { sift_bound_pack(b.as_ptr(), (*lo_out.add(j)).as_mut_ptr()) };
        }
        Ok(())
    })
}

/// Rust implementation of `maint_roll_merge` (splits overlays around the rolled window).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_roll_merge(
    index: *mut c_void,
    sel: *const SiftSegEntry,
    n: c_int,
    rs: *const RollStepC,
    write_cb: unsafe extern "C" fn(
        *mut c_void,
        *const SiftSegEntry,
        c_int,
        *const c_void,
        u64,
        c_int,
        *mut SiftSegEntry,
        *mut c_int,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    out: *mut SiftSegEntry,
    nout_out: *mut c_int,
    nlow_out: *mut c_int,
    nwin_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rr = unsafe { &*rs };
        let nu = n.max(0) as usize;
        let mut over = Vec::with_capacity(nu);
        for i in 0..nu {
            if unsafe { *rr.bounded.add(i) } {
                over.push(unsafe { *sel.add(i) });
            }
        }
        let every = vec![true; nu.max(1)];
        let mut nout = 0i32;
        let mut rest = rr.win;
        let run_rest = |r: &crate::r3_f1_bm_ffi::maint::pick_orch::SiftColWindowFullC,
                        nout: &mut i32|
         -> Result<(), SiftError> {
            let mut w = 0i32;
            host_try(|eb| unsafe {
                write_cb(
                    index,
                    over.as_ptr(),
                    over.len() as c_int,
                    (r as *const crate::r3_f1_bm_ffi::maint::pick_orch::SiftColWindowFullC).cast(),
                    0,
                    1,
                    out.add(*nout as usize),
                    &mut w,
                    eb,
                )
            })?;
            *nout += w;
            Ok(())
        };
        if rr.win.has_lo && !over.is_empty() {
            rest.has_lo = false;
            rest.has_hi = true;
            rest.hi = rr.win.lo;
            rest.bounded = every.as_ptr();
            run_rest(&rest, &mut nout)?;
        }
        let nlow = nout;
        let mut nwin = 0i32;
        host_try(|eb| unsafe {
            write_cb(
                index,
                sel,
                n,
                (&raw const rr.win).cast(),
                rr.bytes,
                rr.parts.max(1),
                out.add(nout as usize),
                &mut nwin,
                eb,
            )
        })?;
        nout += nwin;
        if rr.win.has_hi && !over.is_empty() {
            for g in 0..=(rr.nhigh.max(0) as usize) {
                rest = rr.win;
                rest.has_lo = true;
                rest.lo = if g == 0 { rr.win.hi } else { rr.high[g - 1] };
                rest.has_hi = g < rr.nhigh.max(0) as usize;
                if rest.has_hi {
                    rest.hi = rr.high[g];
                }
                rest.bounded = every.as_ptr();
                run_rest(&rest, &mut nout)?;
            }
        }
        unsafe {
            *nout_out = nout;
            *nlow_out = nlow;
            *nwin_out = nwin;
        }
        Ok(())
    })
}

/// Rust implementation of `maint_view_open` segment opening, stale/overlay classification,
/// part matching, and key overlap marking.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_view_open_segs(
    index: *mut c_void,
    cx: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    v: *mut RewriteViewC,
    units: *mut u32,
    key_cut: bool,
    cut_leaf: c_int,
    conn: *mut c_void,
    scope: *mut c_void,
    spans_cb: unsafe extern "C" fn(
        *mut SiftColSegmentC,
        *mut SbSpansC,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    conn_stale_cb: unsafe extern "C" fn(
        *mut c_void,
        *mut SiftColSegmentC,
        *mut bool,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    scope_stale_cb: unsafe extern "C" fn(
        *mut c_void,
        *mut SiftColSegmentC,
        *mut bool,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    entries: *const SiftSegEntry,
    parts: *const SiftDirPartC,
    nrec: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let vr = unsafe { &mut *v };
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let k = vr.n as usize;
            unsafe { *vr.imm.add(k) = *e };
            let mut sp = ptr::null_mut();
            host_try(|eb| unsafe { sift_rs_cseg_open(index, vr.imm.add(k), cx, &mut sp, eb) })?;
            unsafe { *vr.seg.add(k) = sp };
            host_try(|eb| unsafe { spans_cb(sp, vr.span.add(k), eb) })?;
            unsafe {
                *units.add(k) = (*sp).nsb;
                *vr.over.add(k) = !sift_rs_maint_is_partition(vr.imm.add(k));
            }
            let mut sc = false;
            if !conn.is_null() {
                host_try(|eb| unsafe { conn_stale_cb(conn, sp, &mut sc, eb) })?;
            }
            if sc {
                vr.conn_stale = true;
            }
            let mut ss = false;
            if !sc && !scope.is_null() {
                host_try(|eb| unsafe { scope_stale_cb(scope, sp, &mut ss, eb) })?;
            }
            unsafe { *vr.stale.add(k) = sc || ss };
            vr.n += 1;
        }
        unsafe { sift_rs_col_view_overlays(vr.imm, units, vr.span, vr.n, vr.over) };
        if maint_part_kb.load(Ordering::Relaxed) > 0 && key_cut {
            let mut bad_lin = 0u64;
            if !unsafe { sift_rs_maint_view_match_parts(v, entries, parts, nrec, &mut bad_lin) } {
                return Err(SiftError::CorruptIndex {
                    msg: format!("The lower bound of the partition {bad_lin} is no bound."),
                    detail: String::new(),
                });
            }
            for i in 0..(vr.n as usize) {
                host_try(|eb| unsafe {
                    sift_rs_maint_seg_key_range(
                        *vr.seg.add(i),
                        cut_leaf,
                        vr.klo.add(i),
                        vr.khi.add(i),
                        eb,
                    )
                })?;
            }
            vr.nkover += unsafe {
                sift_rs_col_view_key_overlap(
                    vr.imm,
                    vr.klo,
                    vr.khi,
                    vr.n,
                    maint_after_build.load(Ordering::Relaxed),
                    vr.over,
                    vr.kover,
                )
            };
        }
        Ok(())
    })
}

/// Rust implementation of the input-segment opening + live/carry/exact tally loop in
/// `maint_merge_segments`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_merge_open_inputs(
    index: *mut c_void,
    from: *mut c_void,
    nfrom: c_int,
    icx: *mut HostMemCtx,
    cx: *mut HostMemCtx,
    mb: usize,
    schema: *const SiftColSchema,
    in_ents: *const SiftSegEntry,
    n: c_int,
    nscope: c_int,
    seg_out: *mut *mut SiftColSegmentC,
    same_leaves_cb: unsafe extern "C" fn(
        *const SiftColSchema,
        *const SiftColSchema,
        *mut c_void,
    ) -> bool,
    stamp_older_cb: unsafe extern "C" fn(SiftConnStampC, SiftConnStampC) -> SiftConnStampC,
    carry: *mut [SiftConnStampC; SIFT_SCOPE_JOURNALS],
    exact_out: *mut bool,
    lb_out: *mut u64,
    lu_out: *mut u64,
    lr_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut exact = true;
        let mut lb = 0u64;
        let mut lu = 0u64;
        let mut lr = 0u64;
        for i in 0..(n.max(0) as usize) {
            let mut in_cx = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_cpg_mcxt_create(icx, c"sift_col merge input".as_ptr(), false, &mut in_cx, eb)
            })?;
            let src_rel = if !from.is_null() && (i as c_int) < nfrom {
                from
            } else {
                index
            };
            let mut sp = ptr::null_mut();
            let ent = unsafe { &*in_ents.add(i) };
            host_try(|eb| unsafe { sift_rs_cseg_open(src_rel, ent, in_cx, &mut sp, eb) })?;
            unsafe { *seg_out.add(i) = sp };
            if !unsafe { same_leaves_cb((*sp).schema, schema, index) } {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Segment {} was written for another column layout.",
                        ent.seg_gen
                    ),
                    detail: String::new(),
                });
            }
            let mut ke = false;
            host_try(|eb| unsafe { sift_rs_cseg_kinds_exact(sp, &mut ke, eb) })?;
            exact &= ke;
            let mut lrows = 0u64;
            host_try(|eb| unsafe { sift_rs_cseg_live_rows(sp, &mut lrows, eb) })?;
            let lv = if ent.ndocs > 0 {
                (lrows as f64) / (ent.ndocs as f64)
            } else {
                0.0
            };
            let nsb = unsafe { (*sp).nsb } as usize;
            let mut uu = 0u64;
            for u in 0..nsb {
                uu += u64::from(unsafe { (*(*sp).sbdir.add(u)).len });
            }
            lb += ((ent.bytes as f64) * lv) as u64;
            lu += ((uu as f64) * lv) as u64;
            lr += lrows;
            host_try(|eb| unsafe { sift_cpg_mem_assert(c"col_merge".as_ptr(), cx, mb, eb) })?;
            for k in 0..(nscope.max(0) as usize).min(SIFT_SCOPE_MAX) {
                for j in 0..SIFT_SCOPE_JOURNALS {
                    let s_st = unsafe { (*sp).scope[k][j] };
                    let dst = unsafe { &mut (*carry.add(k))[j] };
                    *dst = if i == 0 {
                        s_st
                    } else {
                        unsafe { stamp_older_cb(*dst, s_st) }
                    };
                }
            }
        }
        unsafe {
            *exact_out = exact;
            *lb_out = lb;
            *lu_out = lu;
            *lr_out = lr;
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn begin_colw_gen(
    wt: *mut c_void,
    seg_gen: u64,
    schema: *const SiftColSchema,
    policy: *const c_void,
    fmt: c_int,
    cx: *mut HostMemCtx,
    budget: usize,
    fill: *mut c_void,
) -> Result<*mut ColSegWriter, SiftError> {
    let mut w = ptr::null_mut();
    host_try(|eb| unsafe {
        sift_rs_colw_begin(
            wt,
            seg_gen,
            schema,
            policy.cast(),
            fmt,
            cx,
            budget,
            &mut w,
            eb,
        )
    })?;
    if !fill.is_null() {
        host_try(|eb| unsafe { sift_rs_colw_set_fill(w, fill.cast(), eb) })?;
    }
    Ok(w)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn begin_colw_with_fill(
    index: *mut c_void,
    wt: *mut c_void,
    schema: *const SiftColSchema,
    policy: *const c_void,
    fmt: c_int,
    cx: *mut HostMemCtx,
    budget: usize,
    fill: *mut c_void,
) -> Result<*mut ColSegWriter, SiftError> {
    let mut seg_gen = 0u64;
    host_try(|eb| unsafe { sift_cpg_store_new_gen(index, &mut seg_gen, eb) })?;
    begin_colw_gen(wt, seg_gen, schema, policy, fmt, cx, budget, fill)
}

/// Rust implementation of `maint_scope_run_write`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_scope_run_write(
    index: *mut c_void,
    r: *const c_void,
    schema: *const SiftColSchema,
    policy: *const c_void,
    pagg_base: *const SiftCPaggSpecC,
    scope_cols: *const *const bool,
    nscope: c_int,
    rep: *mut *mut SiftColBatchC,
    cx: *mut HostMemCtx,
    wt: *mut c_void,
    fill: *mut c_void,
    idx_rows: u64,
    fmt: c_int,
    aim: u32,
    budget: usize,
    out: *mut SiftSegEntry,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let old = unsafe { sift_cpg_mcxt_switch(cx) };
        let mut n = 0i32;
        let step = (|| -> Result<(), SiftError> {
            for s in 0..(nscope.max(0) as usize) {
                let rb = unsafe { *rep.add(s) };
                if unsafe { (*rb).nrows } == 0 {
                    continue;
                }
                let mut pagg = unsafe { *pagg_base };
                let mut cut = [0i32; SIFT_COL_CUT_MAX];
                let nc = unsafe { sift_scope_cut(r, s as c_int, cut.as_mut_ptr()) };
                pagg.lean = true;
                unsafe { sift_cpagg_spec_keep(&mut pagg, schema, *scope_cols.add(s)) };
                let w = begin_colw_with_fill(index, wt, schema, policy, fmt, cx, budget, fill)?;
                unsafe { sift_colw_set_index_rows(w, idx_rows) };
                host_try(|eb| unsafe { sift_rs_colw_set_preagg(w, &pagg, eb) })?;
                host_try(|eb| unsafe { sift_rs_colw_set_keyed(w, aim, cut.as_ptr(), nc, eb) })?;
                let mut wr = 0i32;
                let arr = [rb];
                host_try(|eb| unsafe {
                    sift_rs_colk_write(
                        w.cast(),
                        arr.as_ptr(),
                        1,
                        schema,
                        cut.as_ptr(),
                        nc,
                        sift_colk_unit_rows(aim),
                        cx,
                        0,
                        &mut wr,
                        eb,
                    )
                })?;
                let dst = unsafe { out.add(n as usize) };
                host_try(|eb| unsafe { sift_rs_colw_finish(w, dst, eb) })?;
                unsafe {
                    (*dst).flags |= SIFT_SEG_SCOPE;
                    (*dst).pad = s as u32;
                }
                n += 1;
            }
            Ok(())
        })();
        unsafe { sift_cpg_mcxt_switch(old) };
        step?;
        host_try(|eb| unsafe { sift_host_pg_mcxt_reset(cx, eb) })?;
        for s in 0..(nscope.max(0) as usize) {
            let b = unsafe { sift_cbatch_create(cx, schema) };
            unsafe {
                (*b).keyed = true;
                (*b).unsorted = true;
                *rep.add(s) = b;
            }
        }
        unsafe { *n_out = n };
        Ok(())
    })
}

/// Rust implementation of the entity-segment decode & scope-sorter feeding loops in
/// `maint_scope_refill` (both sampling pass when `is_sample` is true and full pass when false).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_scope_refill_pass(
    index: *mut c_void,
    cx: *mut HostMemCtx,
    ucx: *mut HostMemCtx,
    slice_cx: *mut HostMemCtx,
    schema: *const SiftColSchema,
    ents: *const SiftSegEntry,
    nents: c_int,
    nscope: c_int,
    sf: *mut c_void,
    fk_leaves: *const c_int,
    scope_leaf: *const c_int,
    scope_cols: *const *const bool,
    sorters: *const *mut c_void,
    is_sample: bool,
    budget: usize,
    members_cb: unsafe extern "C" fn(
        *mut c_void,
        c_int,
        *const SiftColBatchC,
        *mut *const i64,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    peak_cb: Option<unsafe extern "C" fn()>,
    sample_next_cb: unsafe extern "C" fn(u64, u32) -> u64,
    counts_io: *mut u64,
    sampled_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut row_buf: *mut u32 = ptr::null_mut();
        let mut key_buf: *mut i64 = ptr::null_mut();
        let mut cap = 0u32;
        let mut sampled = 0u64;
        let ns = nscope.max(0) as usize;
        let ne = nents.max(0) as usize;
        let mut members = vec![ptr::null::<i64>(); ns.max(1)];
        for i in 0..ne {
            let take = if is_sample {
                ((24i64 * (i as i64 + 1) / (ne as i64)) - (24i64 * (i as i64) / (ne as i64)))
                    as usize
            } else {
                0
            };
            if is_sample && take == 0 {
                continue;
            }
            let mut seg_cx = cx;
            if !is_sample {
                host_try(|eb| unsafe {
                    sift_cpg_mcxt_create(
                        cx,
                        c"sift_col scope refill input".as_ptr(),
                        false,
                        &mut seg_cx,
                        eb,
                    )
                })?;
            }
            let pass_res = unsafe {
                with_open_seg(index, ents.add(i), seg_cx, |seg| {
                    let nsb = (*seg).nsb;
                    let mut last = u32::MAX;
                    let iters = if is_sample { take } else { nsb as usize };
                    for j in 0..iters {
                        if is_sample && nsb == 0 {
                            break;
                        }
                        let u = if is_sample {
                            ((2 * j as u64 + 1) * u64::from(nsb) / (2 * take as u64)) as u32
                        } else {
                            j as u32
                        };
                        if is_sample && u == last {
                            continue;
                        }
                        last = u;
                        host_try(|eb| sift_host_pg_mcxt_reset(ucx, eb))?;
                        let b = sift_cbatch_create(ucx, schema);
                        sift_cpg_mcxt_switch(ucx);
                        let dec = host_try(|eb| {
                            sift_rs_cseg_decode_unit(
                                seg,
                                u,
                                b,
                                ptr::null(),
                                ptr::null(),
                                ptr::null_mut(),
                                eb,
                            )
                        });
                        sift_cpg_mcxt_switch(cx);
                        dec?;
                        for s in 0..ns {
                            host_try(|eb| members_cb(sf, s as c_int, b, &mut members[s], eb))?;
                        }
                        if !is_sample {
                            host_try(|eb| {
                                sift_cpg_mem_assert(c"col_scope_refill".as_ptr(), cx, budget, eb)
                            })?;
                        }
                        let nrows = (*b).nrows;
                        let st = (nrows / 256).max(1);
                        let mut fr = 0u32;
                        while fr < nrows {
                            let chunk = (fr + SCOPE_RUN_SLICE).min(nrows) - fr;
                            for s in 0..ns {
                                let fk = &*(*b).col.add(*fk_leaves.add(s) as usize);
                                let nulls_p = if fk.nulls.is_null() {
                                    ptr::null()
                                } else {
                                    fk.nulls.add((fr / 64) as usize)
                                };
                                let o2 = sift_cpg_mcxt_switch(slice_cx);
                                let mut nn = 0u32;
                                let ex = host_try(|eb| {
                                    sift_rs_scope_fill_expand(
                                        sf.cast(),
                                        s as c_int,
                                        members[s].add(fr as usize),
                                        nulls_p,
                                        chunk,
                                        &mut row_buf,
                                        &mut key_buf,
                                        &mut cap,
                                        &mut nn,
                                        eb,
                                    )
                                });
                                sift_cpg_mcxt_switch(o2);
                                ex?;
                                let sorter = *sorters.add(s);
                                let sl = *scope_leaf.add(s);
                                let scols = *scope_cols.add(s);
                                if is_sample {
                                    let mut e = 0u32;
                                    while e < nn {
                                        host_try(|eb| {
                                            sift_rs_colsort_sample_put_scoped(
                                                sorter,
                                                b,
                                                fr + *row_buf.add(e as usize),
                                                sl,
                                                *key_buf.add(e as usize),
                                                scols,
                                                eb,
                                            )
                                        })?;
                                        e = sample_next_cb(u64::from(e), st) as u32;
                                    }
                                } else {
                                    for e in 0..(nn as usize) {
                                        host_try(|eb| {
                                            sift_rs_colsort_put_scoped(
                                                sorter,
                                                b,
                                                fr + *row_buf.add(e),
                                                sl,
                                                *key_buf.add(e),
                                                scols,
                                                eb,
                                            )
                                        })?;
                                    }
                                }
                                *counts_io.add(s) += u64::from(nn);
                            }
                            if !is_sample && let Some(cb) = peak_cb {
                                cb();
                            }
                            fr += SCOPE_RUN_SLICE;
                        }
                        sampled += u64::from(nrows);
                    }
                    Ok(())
                })
            };
            if !is_sample {
                let del = host_try(|eb| unsafe { sift_host_pg_mcxt_delete(seg_cx, eb) });
                pass_res?;
                del?;
            } else {
                pass_res?;
            }
        }
        if !sampled_out.is_null() {
            unsafe { *sampled_out = sampled };
        }
        Ok(())
    })
}
