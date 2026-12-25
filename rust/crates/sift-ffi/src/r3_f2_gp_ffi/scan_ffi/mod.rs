//! Format 2 index scan orchestration replacing `src/host_pg/f2_scan_pg.c` and
//! `src/host_pg/f2_scan_pg_sparse.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_f2_l0::scan_algo` and thin PG leaf primitives in `src/host_pg/f2_scan_pg.c`.

pub mod exec_gran;
pub mod exec_walk;
pub mod op_dispatch;
mod op_dispatch_ops;
pub mod sparse_gran;
pub mod sparse_part;
pub mod sparse_run;
pub mod types;

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_f2_l0::scan_algo::{
    TopNBound, active_rows_sparse, apply_dead_to_live, bound_excludes, build_col_has_exc,
    collect_payload_chunks, collect_pred_chunks, first_reaching_partition,
    last_overlapping_partition, part_skipped_bsearch, scan_bitmap_answers,
};
use sift_f2_l0::wire::SIFT_BOUND_BYTES;
use sift_host::SiftError;

use crate::f2_derived_compact_ffi::scope::sift_scope_router_wants_part;
use crate::f2_part_l0_ffi::zone_verdict::SiftZone;
use crate::f2_storage::col_delta::{CPlanSnapshotPrefix, run_pg, run_pg_out, sift_cd_pg_mcxt_op};
use crate::f2d_storage_ffi::abi::{CColDef, CColPred, CVariantExcSummary};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::prune_ffi::{CF2TimeWin, sift_f2_part_overlaps};
use crate::f2d_storage_ffi::pull_prune_ffi::sift_f2_time_window_clean_flags;
use crate::f2e_f2agg_ffi::pred::eval::sift_f2_undecided;
use crate::f2e_f2agg_ffi::scan_bridge::{
    sift_f2_scan_bridge_part_skip, sift_f2_scan_tid_part_skip,
};
use crate::f2e_f2agg_ffi::scan_zones::sift_f2_entry_meets_keys;
use crate::r3_f2_fm_ffi::col_delta_idx::CColView;
use crate::r3_f2_gp_ffi::proj_scan_ffi::CF2Bound;
use crate::r3_f2_gp_ffi::scan_ffi::types::{
    COLOP_EQ, COLOP_IN, COLOP_PREFIX, CPartPreds, CScanOp, CScanPgInfo, CSiftCfiltPred,
    CSiftF2Batch, CSiftLazyGranule, FLG_HAS_SINK, FLG_RECHECK_ALL, FLG_TIDS_UNNEEDED,
    GSTAT_BYTES_COMP, GSTAT_DIRTY, SIFT_CFILT_WORDS, SIFT_COLOP_EXT_BASE, SIFT_DV_MASK_WORDS,
    SIFT_POINT_ROWS_MAX, STAT_EXACT, STAT_RECHECK, V_MAYBE, load_chunks_and_stat, load_dead_mask,
    pg_op, sift_scan_pg_gran_stat, sift_scan_pg_misc_cb, sift_scan_pg_set, sift_scan_pg_stat,
};
use crate::r3_f2_pc_ffi::pg_alloc_cur;

pub(crate) fn cur_mcxt() -> *mut c_void {
    // SAFETY: reads `CurrentMemoryContext`.
    unsafe { sift_cd_pg_mcxt_op(0, ptr::null_mut()) }
}

pub(crate) unsafe fn scan_emit_impl(
    s: *mut c_void,
    schema: *const CSiftColSchema,
    tid: u64,
    v: c_int,
    views: *const CColView,
    r: c_int,
) -> Result<(), SiftError> {
    let info = unsafe { CScanPgInfo::load(s) };
    let maybe = v == V_MAYBE || info.flag(FLG_RECHECK_ALL);
    unsafe { sift_scan_pg_stat(if maybe { STAT_RECHECK } else { STAT_EXACT }, 1) };
    let mut op = CScanOp {
        s,
        schema,
        p0: views.cast_mut().cast(),
        u0: tid,
        k: r,
        b0: maybe,
        ..Default::default()
    };
    pg_op(1, &mut op)?;
    unsafe { sift_scan_pg_set(s, 7, 1) };
    Ok(())
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_scan_emit`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_emit(
    s: *mut c_void,
    schema: *const CSiftColSchema,
    tid: u64,
    v: c_int,
    views: *const CColView,
    r: c_int,
) {
    run_pg(ptr::null_mut(), || {
        // SAFETY: caller guarantees valid `s` and `schema`.
        unsafe { scan_emit_impl(s, schema, tid, v, views, r) }
    });
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_bound_excludes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_bound_excludes(
    b: *const CF2Bound,
    z: *const SiftZone,
    exceptions: bool,
) -> bool {
    // SAFETY: pointers are null-checked with `as_ref`.
    match unsafe { (b.as_ref(), z.as_ref()) } {
        (Some(br), Some(zr)) => {
            let bound = TopNBound {
                active: br.active,
                desc: br.desc,
                nulls_first: br.nulls_first,
                ties: br.ties,
                worst_null: br.worst_null,
                value: br.value,
            };
            bound_excludes(
                &bound,
                zr.min_bits,
                zr.max_bits,
                zr.nnull,
                zr.flags,
                exceptions,
            )
        }
        _ => false,
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_scan_active_rows`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_active_rows(
    active: *const u64,
    live: u32,
    n: c_int,
    rows: *mut u16,
) -> c_int {
    let nr = n.max(0) as usize;
    let nw = nr.div_ceil(64);
    // SAFETY: `active` covers `nw` words and `rows` has room for `SIFT_POINT_ROWS_MAX`.
    let (act, dst) = unsafe {
        (
            crate::guard::opt_slice(active, nw),
            crate::guard::opt_slice_mut(rows, SIFT_POINT_ROWS_MAX),
        )
    };
    active_rows_sparse(act, live, nr, dst) as c_int
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_scan_bitmap_answers`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_bitmap_answers(
    s: *const c_void,
    decided: *const bool,
    pend_hit: bool,
    few: bool,
) -> bool {
    // SAFETY: reads `F2Scan` summary flags.
    let info = unsafe { CScanPgInfo::load(s) };
    // SAFETY: `decided` covers `info.npreds` entries.
    let dec = unsafe { crate::guard::opt_slice(decided, info.npreds.max(0) as usize) };
    scan_bitmap_answers(
        info.flag(FLG_HAS_SINK),
        info.nsink_leaves,
        !info.bridge.is_null(),
        info.flag(FLG_TIDS_UNNEEDED),
        pend_hit,
        few,
        dec,
    )
}

pub(crate) unsafe fn scan_sink_bitmap_impl(
    s: *mut c_void,
    schema: *const CSiftColSchema,
    dg: *const c_void,
    snap: *mut c_void,
    active: *const u64,
    n: c_int,
) -> Result<(), SiftError> {
    let mut dead = [0u64; SIFT_DV_MASK_WORDS];
    let mut live = [0u64; SIFT_CFILT_WORDS + 2];
    let maybe = [0u64; SIFT_CFILT_WORDS + 2];
    let nw = (n.max(0) as usize).div_ceil(64);
    let has_dead = unsafe { load_dead_mask(dg, snap, &mut dead)? };
    if has_dead {
        unsafe { sift_scan_pg_gran_stat(s, GSTAT_DIRTY, n.max(0) as u64) };
    }
    let act = unsafe { crate::guard::opt_slice(active, nw) };
    apply_dead_to_live(act, has_dead.then_some(&dead[..nw]), nw, &mut live[..nw]);
    let nc = unsafe { (*schema).ncols }.max(0) as usize;
    let views = pg_alloc_cur(nc.max(1) * size_of::<CColView>(), true)?.cast::<CColView>();
    let info = unsafe { CScanPgInfo::load(s) };
    let mut batch = CSiftF2Batch {
        views,
        tid: ptr::null(),
        live: live.as_ptr(),
        scores: info.bscores,
        maybe: maybe.as_ptr(),
        part: info.part,
        n,
        _pad0: 0,
        _tail: [0; 4],
    };
    let mut op = CScanOp {
        s,
        p0: (&raw mut batch).cast(),
        ..Default::default()
    };
    pg_op(18, &mut op)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_scan_sink_bitmap`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_sink_bitmap(
    s: *mut c_void,
    schema: *const CSiftColSchema,
    dg: *const c_void,
    snap: *mut c_void,
    active: *const u64,
    n: c_int,
) {
    run_pg(ptr::null_mut(), || {
        // SAFETY: caller upholds valid pointers.
        unsafe { scan_sink_bitmap_impl(s, schema, dg, snap, active, n) }
    });
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `compile_preds`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn compile_preds(s: *mut c_void, schema: *const CSiftColSchema) {
    run_pg(ptr::null_mut(), || {
        let mut op = CScanOp {
            s,
            schema,
            ..Default::default()
        };
        pg_op(3, &mut op)
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn part_cfilt_impl(
    rel: *mut c_void,
    part: *const CSiftPart,
    schema: *const CSiftColSchema,
    exc: *const CVariantExcSummary,
    nexc: c_int,
    preds: *const CColPred,
    npreds: c_int,
    cf_ok: *const bool,
    cf: *mut CSiftCfiltPred,
) -> Result<bool, SiftError> {
    if npreds <= 0 {
        return Ok(true);
    }
    let nc = unsafe { (*schema).ncols }.max(0) as usize;
    let col_has_exc = if nexc > 0 {
        let mut ecols = Vec::with_capacity(nexc as usize);
        for i in 0..nexc as usize {
            ecols.push(unsafe { (*exc.add(i)).col } as c_int);
        }
        Some(build_col_has_exc(&ecols, nc))
    } else {
        None
    };
    for k in 0..npreds as usize {
        let (p, ok_k, cfk) = unsafe { (&*preds.add(k), *cf_ok.add(k), &mut *cf.add(k)) };
        let col_def = unsafe { &*(*schema).cols.add(p.col as usize) };
        let is_ext = p.op >= SIFT_COLOP_EXT_BASE;
        let is_str = (is_ext || (ok_k && cfk.str_flag))
            && !unsafe {
                sift_f2_undecided(
                    (col_def as *const CColDef).cast(),
                    (p as *const CColPred).cast(),
                )
            };
        if is_str {
            let mut op = CScanOp {
                rel,
                part,
                k: p.col,
                p0: (cfk as *mut CSiftCfiltPred).cast(),
                p1: (p as *const CColPred).cast_mut().cast(),
                b0: false,
                ..Default::default()
            };
            pg_op(4, &mut op)?;
            if op.b1 {
                if op.u0 == 0 {
                    let blocked = if let Some(ref flags) = col_has_exc {
                        if (p.col as usize) < flags.len() && flags[p.col as usize] {
                            let mut eop = CScanOp {
                                rel,
                                part,
                                schema,
                                k: p.col,
                                p0: (p as *const CColPred).cast_mut().cast(),
                                p1: exc.cast_mut().cast(),
                                n: nexc,
                                b1: true,
                                ..Default::default()
                            };
                            pg_op(5, &mut eop)?;
                            eop.b0
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if !blocked {
                        return Ok(false);
                    }
                }
                continue;
            }
        }
        if ok_k && cfk.str_flag && (p.op == COLOP_EQ || p.op == COLOP_IN || p.op == COLOP_PREFIX) {
            let mut op = CScanOp {
                rel,
                part,
                k: p.col,
                p0: (cfk as *mut CSiftCfiltPred).cast(),
                p1: (p as *const CColPred).cast_mut().cast(),
                b0: true,
                ..Default::default()
            };
            pg_op(4, &mut op)?;
        }
    }
    Ok(true)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_part_cfilt`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_part_cfilt(
    rel: *mut c_void,
    part: *const CSiftPart,
    schema: *const CSiftColSchema,
    exc: *const CVariantExcSummary,
    nexc: c_int,
    preds: *const CColPred,
    npreds: c_int,
    cf_ok: *const bool,
    cf: *mut CSiftCfiltPred,
) -> bool {
    run_pg_out(rel, false, || {
        // SAFETY: caller guarantees valid pointers.
        unsafe { part_cfilt_impl(rel, part, schema, exc, nexc, preds, npreds, cf_ok, cf) }
    })
}

pub(crate) unsafe fn scan_part_preds_impl(
    rel: *mut c_void,
    s: *const c_void,
    schema: *const CSiftColSchema,
    part: *const CSiftPart,
    exc: *const CVariantExcSummary,
    nexc: c_int,
    pp: *mut CPartPreds,
) -> Result<bool, SiftError> {
    let ppr = unsafe { &mut *pp };
    ppr.skip = ptr::null_mut();
    ppr.sq = ptr::null_mut();
    ppr.cf = ptr::null_mut();
    let info = unsafe { CScanPgInfo::load(s) };
    if info.npreds <= 0 {
        return Ok(true);
    }
    let np = info.npreds as usize;
    ppr.sq = pg_alloc_cur(np * size_of::<*mut c_void>(), true)?.cast();
    ppr.cf = pg_alloc_cur(np * size_of::<CSiftCfiltPred>(), false)?.cast();
    unsafe { ptr::copy_nonoverlapping(info.cf, ppr.cf, np) };
    if !unsafe {
        part_cfilt_impl(
            rel,
            part,
            schema,
            exc,
            nexc,
            info.preds,
            info.npreds,
            info.cf_ok,
            ppr.cf,
        )?
    } {
        return Ok(false);
    }
    let mut op = CScanOp {
        rel,
        part,
        ..Default::default()
    };
    pg_op(6, &mut op)?;
    ppr.skip = op.p0;
    if !ppr.skip.is_null() {
        for k in 0..np {
            let p = unsafe { &*info.preds.add(k) };
            let mut qop = CScanOp {
                s: s.cast_mut(),
                schema,
                k: p.col,
                n: k as c_int,
                p1: ppr.skip,
                p2: (p as *const CColPred).cast_mut().cast(),
                p3: unsafe { ppr.cf.add(k) }.cast(),
                ..Default::default()
            };
            pg_op(7, &mut qop)?;
            unsafe { *ppr.sq.add(k) = qop.p0 };
        }
    }
    Ok(true)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_scan_part_preds`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_part_preds(
    rel: *mut c_void,
    s: *const c_void,
    schema: *const CSiftColSchema,
    part: *const CSiftPart,
    exc: *const CVariantExcSummary,
    nexc: c_int,
    pp: *mut CPartPreds,
) -> bool {
    run_pg_out(rel, false, || {
        // SAFETY: caller upholds valid pointers.
        unsafe { scan_part_preds_impl(rel, s, schema, part, exc, nexc, pp) }
    })
}

pub(crate) unsafe fn load_pred_chunks_impl(
    rel: *mut c_void,
    s: *const c_void,
    schema: *const CSiftColSchema,
    lg: *mut CSiftLazyGranule,
    decided: *const bool,
) -> Result<(), SiftError> {
    let info = unsafe { CScanPgInfo::load(s) };
    let np = info.npreds.max(0) as usize;
    let mut pcols = Vec::with_capacity(np);
    let mut pnleaves = Vec::with_capacity(np);
    for k in 0..np {
        let p = unsafe { &*info.preds.add(k) };
        pcols.push(p.col);
        let mut mop = CScanOp {
            schema,
            k: p.col,
            p0: (p as *const CColPred).cast_mut().cast(),
            ..Default::default()
        };
        unsafe { sift_scan_pg_misc_cb(5, &mut mop) };
        pnleaves.push(mop.n);
    }
    let nloaded = (unsafe { (*schema).ncols }.max(0) as usize) + 1;
    let (dec, ld) = unsafe {
        (
            crate::guard::opt_slice(decided, np),
            crate::guard::opt_slice((*lg).loaded, nloaded),
        )
    };
    let chunks = collect_pred_chunks(&pcols, &pnleaves, dec, ld);
    unsafe { load_chunks_and_stat(rel, s, lg, &chunks)? };
    Ok(())
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `load_pred_chunks`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn load_pred_chunks(
    rel: *mut c_void,
    s: *const c_void,
    schema: *const CSiftColSchema,
    lg: *mut CSiftLazyGranule,
    decided: *const bool,
) {
    run_pg(rel, || {
        // SAFETY: caller guarantees valid pointers.
        unsafe { load_pred_chunks_impl(rel, s, schema, lg, decided) }
    });
}

pub(crate) unsafe fn load_payload_chunks_impl(
    rel: *mut c_void,
    s: *const c_void,
    lg: *mut CSiftLazyGranule,
    need_tids: bool,
) -> Result<(), SiftError> {
    let info = unsafe { CScanPgInfo::load(s) };
    let nloaded = unsafe { (*lg).nchunks }.max(0) as usize;
    let (rl, sl, ld) = unsafe {
        (
            crate::guard::opt_slice(info.ret_leaf, info.nret.max(0) as usize),
            crate::guard::opt_slice(info.sink_leaves, info.nsink_leaves.max(0) as usize),
            crate::guard::opt_slice((*lg).loaded, nloaded),
        )
    };
    let chunks = collect_payload_chunks(need_tids, info.flag(FLG_HAS_SINK), rl, sl, ld);
    unsafe { load_chunks_and_stat(rel, s, lg, &chunks)? };
    Ok(())
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `load_payload_chunks`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn load_payload_chunks(
    rel: *mut c_void,
    s: *const c_void,
    lg: *mut CSiftLazyGranule,
    need_tids: bool,
) {
    run_pg(rel, || {
        // SAFETY: caller guarantees valid pointers.
        unsafe { load_payload_chunks_impl(rel, s, lg, need_tids) }
    });
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `load_rest`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn load_rest(
    rel: *mut c_void,
    s: *const c_void,
    schema: *const CSiftColSchema,
    lg: *mut CSiftLazyGranule,
    decided: *const bool,
    need_tids: bool,
) {
    run_pg(rel, || {
        // SAFETY: caller guarantees valid pointers.
        unsafe {
            load_pred_chunks_impl(rel, s, schema, lg, decided)?;
            load_payload_chunks_impl(rel, s, lg, need_tids)
        }
    });
}

fn partition_search_plan(
    plan: *const CPlanSnapshotPrefix,
    from: c_int,
    bound: *const u8,
    find_last: bool,
) -> c_int {
    // SAFETY: `plan` is a valid `SiftPlanSnapshot`; `partitions` has `npartitions` entries.
    let (n, parts, bnd) = unsafe {
        let p = &*plan;
        let n = p.npartitions.max(0) as usize;
        let parts = crate::guard::opt_slice(p.partitions, n);
        let bnd = if bound.is_null() {
            None
        } else {
            Some(&*bound.cast::<[u8; SIFT_BOUND_BYTES]>())
        };
        (n, parts, bnd)
    };
    if find_last {
        last_overlapping_partition(n, from.max(0) as usize, bnd, |i| {
            (&parts[i].key_lo, &parts[i].key_hi)
        })
    } else {
        first_reaching_partition(n, bnd, |i| (&parts[i].key_lo, &parts[i].key_hi)) as c_int
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_first_reaching`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_first_reaching(
    plan: *const CPlanSnapshotPrefix,
    lo: *const u8,
) -> c_int {
    partition_search_plan(plan, 0, lo, false)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_last_overlapping`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_last_overlapping(
    plan: *const CPlanSnapshotPrefix,
    from: c_int,
    hi: *const u8,
) -> c_int {
    partition_search_plan(plan, from, hi, true)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_part_wanted`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_part_wanted(
    s: *mut c_void,
    tv: *const CSiftPartTailView,
    d: *const CSiftPartDesc,
) -> bool {
    // SAFETY: reads `F2Scan` summary fields and checks all part-level pruning gates.
    unsafe {
        let info = CScanPgInfo::load(s);
        let desc = &*d;
        let has_cd = (*tv).has_col_delta;
        let skip_sl = crate::guard::opt_slice(info.skip_gens, info.nskip_gens.max(0) as usize);
        (info.router.is_null() || sift_scope_router_wants_part(info.router.cast(), desc.part_gen))
            && sift_f2_part_overlaps(d.cast(), info.keys_ptr.cast())
            && !part_skipped_bsearch(skip_sl, desc.part_gen)
            && !sift_f2_scan_bridge_part_skip(s, has_cd, d.cast())
            && !sift_f2_scan_tid_part_skip(s, has_cd, d.cast())
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_select_entry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_select_entry(
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    keys: *const c_void,
    time: *const CF2TimeWin,
    win: *mut CF2TimeWin,
) -> bool {
    // SAFETY: computes clean time window and checks entry key overlap.
    unsafe {
        let flags = if (*tv).has_col_delta {
            crate::f2_storage::col_delta::cd_anchor_of(&*tv).flags
        } else {
            0
        };
        *win = sift_f2_time_window_clean_flags(flags, time);
        sift_f2_entry_meets_keys(e.cast(), keys.cast())
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_scan_count`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_count(scan: *mut c_void) {
    run_pg(ptr::null_mut(), || {
        let mut op = CScanOp {
            p0: scan,
            ..Default::default()
        };
        pg_op(36, &mut op)
    });
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_scan_plan_get`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_plan_get(
    rel: *mut c_void,
    s: *const c_void,
) -> *const CPlanSnapshotPrefix {
    run_pg_out(rel, ptr::null(), || {
        let mut op = CScanOp {
            rel,
            s: s.cast_mut(),
            ..Default::default()
        };
        pg_op(37, &mut op)?;
        Ok(op.p0.cast())
    })
}
