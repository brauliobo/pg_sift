use crate::abi::agg::CSiftParArenas;
use crate::abi::entry::sift_agg_group_fold_rec;
use crate::abi::par::{
    PG_DEBUG1, SIFT_CMP_GT, SIFT_CMP_LT, SIFT_PAR_GROUP_BY_KEY, SIFT_PAR_GROUP_LOW,
    SIFT_PAR_GROUP_TOPK_MAX, SIFT_PAR_ITEMS_MIN,
};
use crate::abi::pg_leaves::opaque;
use crate::abi::pg_leaves::{
    agg_exact_float, c_try, elog_str, fast_natts, invariant_check, list_len, mcxt_alloc,
    mcxt_alloc0, mcxt_cur, ordering_op_properties, palloc, pwt_pg_entry, sift_collate_is_c,
};
use crate::abi::spec::{CSiftAggCall, CSiftAggScanStats, CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::abi::win_topn::CParQual;
use crate::group::abi::CSiftAggGroup;
use crate::group::cmp::CSiftArena;
use crate::group::rec::{
    CSiftAggAccIn, CSiftAggStrIn, sift_agg_group_bulk_begin, sift_agg_group_bulk_end,
};
use crate::host::{
    sift_mem_allocset_create, sift_par_arenas_create, sift_par_pool_threads, sift_pin_win_end,
    sift_pin_win_feed, sift_pin_win_items, sift_pin_win_new, sift_pin_win_refused,
    sift_pin_win_release, sift_pin_win_replay, sift_pin_win_rows, sift_rs_par_arenas_size,
    sift_rs_par_group_sizes,
};
use crate::par::group::CSiftParGroupBatch as CParGroupBatch;
use crate::par::group_key::{CSiftParGroupRow, pgk_word_rec_size, sift_par_group_spec_holds};
use crate::par::group_p2::{sift_par_group_create, sift_par_group_ops, sift_par_group_records};
use crate::par::kinds::{CParKind, CSiftAggParScan, PAR_KIND_DISTINCT, PAR_KIND_ROWS};
use crate::par::pin::par_quals_of;
use crate::par::rows::{CSiftParOps, par_run_ring};
use crate::par::run::{CParShape, sift_rs_par_grp_shape_core};
use crate::par::run_fill::sift_rs_par_grp_fill;
use crate::par::threads::{sift_rs_par_add_leaf, sift_rs_par_unpack_grp_emit};
use crate::par::tseries::CSiftErr;
use crate::par::wordsink::SIFT_PAR_GROUP_MAX_SUM;
use crate::shared::plan::par_compute::CParSizes;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SIFT_STR_NULL;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
#[inline]
const fn cmp_slot_words(n: u32) -> u64 {
    (n as u64) + 1
}
pub unsafe fn par_add_leaf(sh: *mut CParShape, leaf: c_int, codes: bool) -> c_int {
    unsafe {
        pwt_pg_entry(|| {
            let sh = &mut *sh;
            let r = sift_rs_par_add_leaf(
                sh.leaf,
                sh.codes,
                &raw mut sh.nleaves,
                sh.leaf_cap,
                leaf,
                codes,
            );
            invariant_check(r != -2, "parallel scan: more leaves than relation columns")?;
            Ok(r)
        })
    }
}
unsafe fn shape_of(
    sp: &CSiftAggSpec,
    first: *const c_int,
    sh: &mut CParShape,
    base: &CParShape,
    quals: *mut CParQual,
) -> bool {
    unsafe {
        if sp.nparts != 0
            || !sp.ext.is_null()
            || !sp.jsonqual.is_null()
            || !sp.jmembers.is_null()
            || sp.text_indexoid != 0
            || !sp.pgexpr.is_null()
        {
            return false;
        }
        let kinds: [&CParKind; 3] = [&PAR_KIND_GROUP, &PAR_KIND_DISTINCT, &PAR_KIND_ROWS];
        for kind in kinds {
            sift_pg_base::guard::copy_opt(base, sh, 1);
            sh.kind = ptr::from_ref(kind).cast();
            let Some(shape_fn) = kind.shape else {
                continue;
            };
            if shape_fn(sp, first, sh) && par_quals_of(sp, first, sh, quals) {
                return true;
            }
        }
        false
    }
}
unsafe fn fit_threads(
    sh: &CParShape,
    ge: u32,
    rows: u64,
    mt: c_int,
) -> Option<(c_int, CParSizes, usize)> {
    unsafe {
        let sizes_fn = (*sh.kind.cast::<CParKind>()).sizes?;
        let mut sz = CParSizes::default();
        let mut st = 0usize;
        for n in (2..=mt).rev() {
            sizes_fn(sh, ge, rows, n, &raw mut sz);
            if sift_rs_par_arenas_size(n, &raw const sz, &raw mut st) {
                return Some((n, sz, st));
            }
        }
        None
    }
}
pub unsafe fn sift_agg_par_wanted(sp: *const CSiftAggSpec) -> bool {
    unsafe {
        let sp = &*sp;
        let mut base: CParShape = sift_pg_base::zero::FromZeros::new_zeroed();
        base.table = sp.is_table;
        let mut sh: CParShape = sift_pg_base::zero::FromZeros::new_zeroed();
        shape_of(sp, ptr::null(), &mut sh, &base, ptr::null_mut())
            && fit_threads(&sh, sp.groups_est, 0, sift_par_pool_threads()).is_some()
    }
}
/* ---- SiftParOps callbacks for SiftAggParScan ---- */
#[inline]
unsafe fn scan_kind_ptr(p: *const CSiftAggParScan) -> &'static CParKind {
    unsafe { &*(*p).sh.kind.cast::<CParKind>() }
}
unsafe fn op_partial_ptr(p: *const CSiftAggParScan) -> bool {
    unsafe {
        let k = scan_kind_ptr(p);
        (*p).npending > 0 && (k.drains || k.partial.is_some())
    }
}
unsafe extern "C" fn op_feed(vp: *mut c_void, it: u32) -> bool {
    unsafe {
        let p = vp.cast::<CSiftAggParScan>();
        let k = scan_kind_ptr(p);
        let jobs = sift_pin_win_items((*p).win.cast());
        let mut job = (*p).next_job;
        if let Some(skip_fn) = k.skip {
            job = (job..jobs).find(|&j| !skip_fn(p, j)).unwrap_or(jobs);
        }
        (*p).next_job = (job + 1).min(jobs);
        if job >= jobs {
            return false;
        }
        *(*p).job_of.add(it as usize) = job;
        sift_pin_win_feed((*p).win.cast(), it, job)
    }
}
unsafe extern "C" fn op_rel(vp: *mut c_void, it: u32) {
    unsafe { sift_pin_win_release((*vp.cast::<CSiftAggParScan>()).win.cast(), it) };
}
unsafe extern "C" fn op_fb(vp: *mut c_void, it: u32) {
    unsafe {
        let p = vp.cast::<CSiftAggParScan>();
        let job = *(*p).job_of.add(it as usize);
        let np = (*p).npending as usize;
        *(*p).pending.add(np) = job;
        (*p).npending = (np + 1) as u32;
    }
}
unsafe extern "C" fn op_p1(
    vp: *mut c_void,
    t: c_int,
    l: u32,
    h: u32,
    s: *mut CSiftArena,
    d: *mut u32,
    e: *mut CSiftErr,
) -> bool {
    sift_pg_base::ffi_catch_or!(false, unsafe {
        let p = vp.cast::<CSiftAggParScan>();
        let Some(f) = (*scan_kind_ptr(p).ops).phase1 else {
            return false;
        };
        f((*p).op.cast(), t, l, h, s, d, e)
    })
}
unsafe extern "C" fn op_prep(vp: *mut c_void, t: c_int, e: *mut CSiftErr) -> bool {
    sift_pg_base::ffi_catch_or!(false, unsafe {
        let p = vp.cast::<CSiftAggParScan>();
        let Some(f) = (*scan_kind_ptr(p).ops).prepare else {
            return false;
        };
        f((*p).op.cast(), t, e)
    })
}
unsafe extern "C" fn op_seal(vp: *mut c_void, np: *mut u32, e: *mut CSiftErr) -> bool {
    unsafe {
        let p = vp.cast::<CSiftAggParScan>();
        *np = 0;
        if op_partial_ptr(p) {
            return true;
        }
        match (*scan_kind_ptr(p).ops).seal {
            None => true,
            Some(f) => f((*p).op.cast(), np, e),
        }
    }
}
unsafe extern "C" fn op_p2(
    vp: *mut c_void,
    t: c_int,
    pt: u32,
    w: *mut CSiftArena,
    e: *mut CSiftErr,
) -> bool {
    sift_pg_base::ffi_catch_or!(false, unsafe {
        let p = vp.cast::<CSiftAggParScan>();
        let Some(f) = (*scan_kind_ptr(p).ops).phase2 else {
            return false;
        };
        f((*p).op.cast(), t, pt, w, e)
    })
}
unsafe extern "C" fn op_fin(vp: *mut c_void) {
    sift_pg_base::ffi_catch_or!((), unsafe {
        let p = vp.cast::<CSiftAggParScan>();
        let k = scan_kind_ptr(p);
        (*p).finishing = true;
        if op_partial_ptr(p) {
            if let Some(part_fn) = k.partial {
                part_fn(p);
            } else if let Some(drain_fn) = (*k.ops).overflow_drain {
                drain_fn((*p).op.cast(), ptr::null(), 0);
            }
            return;
        }
        let is_group = ptr::eq(k as *const CParKind, &raw const PAR_KIND_GROUP);
        if is_group
            && (*p).sh.gs.topk == 0
            && (*p).sh.gs.strs == 0
            && (*(*p).spec).topk == 0
            && sift_agg_group_bulk_begin((*p).g.cast(), sift_par_group_records((*p).op.cast()))
        {
            if let Some(fin_fn) = (*k.ops).finish {
                fin_fn((*p).op.cast());
            }
            sift_agg_group_bulk_end((*p).g.cast());
        } else if let Some(fin_fn) = (*k.ops).finish {
            fin_fn((*p).op.cast());
        }
    })
}
unsafe extern "C" fn op_ovf(vp: *mut c_void, l: *const c_void, nl: u32) {
    sift_pg_base::ffi_catch_or!((), unsafe {
        let p = vp.cast::<CSiftAggParScan>();
        let k = scan_kind_ptr(p);
        if k.drains
            && let Some(drain_fn) = (*k.ops).overflow_drain
        {
            drain_fn((*p).op.cast(), l, nl);
        }
    })
}
static RUN_OPS: CSiftParOps = CSiftParOps {
    feed_slot: (op_feed as *const u8).cast(),
    release_slot: (op_rel as *const u8).cast(),
    may_feed: ptr::null(),
    release_emits: false,
    _pad: [0; 7],
    fallback_item: (op_fb as *const u8).cast(),
    phase1: Some(op_p1),
    prepare: Some(op_prep),
    seal: Some(op_seal),
    phase2: Some(op_p2),
    finish: Some(op_fin),
    overflow_drain: Some(op_ovf),
};
pub unsafe extern "C" fn sift_agg_par_begin(
    spec: *const CSiftAggSpec,
    g: *mut CSiftAggGroup,
    rows: *mut sift_abi::handles::SiftAggRows,
    st: *mut CSiftAggScanStats,
    first: *const c_int,
    idx: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    ok: *const c_void,
    parg: *mut c_void,
) -> *mut CSiftAggParScan {
    unsafe {
        pwt_pg_entry(|| {
            let sp = &*spec;
            let pool = sift_par_pool_threads();
            if pool < 2 || sp.rows != !rows.is_null() || g.is_null() == rows.is_null() {
                return Ok(ptr::null_mut());
            }
            let nq = list_len(sp.vqual.cast());
            let natts = fast_natts(opaque(idx)) as i32;
            let cx = c_try(|| sift_mem_allocset_create(mcxt_cur(), c"sift agg par scan".as_ptr()))?;
            let p = &mut *mcxt_alloc0(cx.cast(), size_of::<CSiftAggParScan>())?
                .cast::<CSiftAggParScan>();
            let mut base: CParShape = sift_pg_base::zero::FromZeros::new_zeroed();
            base.table = sp.is_table;
            base.leaf_cap = natts;
            base.leaf = mcxt_alloc(cx.cast(), (natts as usize) * size_of::<c_int>())?.cast();
            base.codes = mcxt_alloc(cx.cast(), natts as usize)?.cast();
            let quals = if nq > 0 {
                mcxt_alloc(cx.cast(), (nq as usize) * size_of::<CParQual>())?.cast::<CParQual>()
            } else {
                ptr::null_mut()
            };
            if !shape_of(sp, first, &mut p.sh, &base, quals)
                || fit_threads(&p.sh, sp.groups_est, 0, pool).is_none()
            {
                c_try(|| MemoryContextDelete(cx.cast()))?;
                return Ok(ptr::null_mut());
            }
            p.cx = cx.cast();
            p.acc = if sp.naggs > 0 {
                mcxt_alloc(cx.cast(), (sp.naggs as usize) * size_of::<CSiftAggAccIn>())?.cast()
            } else {
                ptr::null_mut()
            };
            p.spec = spec;
            p.g = g;
            p.rows = rows.cast();
            p.stats = st.cast();
            p.index = idx;
            p.win = c_try(|| {
                sift_pin_win_new(
                    idx,
                    snap,
                    p.sh.leaf,
                    p.sh.nleaves,
                    (2 * pool) as u32,
                    ok,
                    parg,
                )
            })?
            .cast();
            if let Some(setup_fn) = scan_kind_ptr(p).setup {
                c_try(|| setup_fn(p))?;
            }
            Ok(ptr::from_mut(p))
        })
    }
}
pub unsafe extern "C" fn sift_agg_par_window(p: *mut CSiftAggParScan) -> *mut c_void {
    unsafe { (*p).win }
}
fn run_replay_from(p: &mut CSiftAggParScan, first: u32) -> Result<(), SiftError> {
    unsafe {
        let items = sift_pin_win_items(p.win.cast());
        for j in first..items {
            c_try(|| sift_pin_win_replay(p.win, j))?;
        }
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_par_end(p: *mut CSiftAggParScan) {
    unsafe {
        pwt_pg_entry(|| {
            let items = sift_pin_win_items((*p).win.cast());
            let mt = sift_par_pool_threads().min(items.max(1) as i32);
            let stats_ptr = (*p).stats.cast::<CSiftAggScanStats>();
            let body_res = (|| -> Result<(), SiftError> {
                if items == 0 {
                    return Ok(());
                }
                let kind = scan_kind_ptr(p);
                let fit = fit_threads(
                    &(*p).sh,
                    (*(*p).spec).groups_est,
                    sift_pin_win_rows((*p).win),
                    mt,
                );
                let Some((nt, sz, st)) = fit else {
                    elog_str(
                        PG_DEBUG1,
                        &format!(
                            "sift agg: {} granules replayed by the scan ({} refused, {} rows read)",
                            items,
                            sift_pin_win_refused((*p).win.cast()),
                            (*stats_ptr).rows
                        ),
                    )?;
                    return run_replay_from(&mut *p, 0);
                };
                if (!kind.merges
                    && ((*stats_ptr).rows > 0
                        || (*stats_ptr).grans_preagg > 0
                        || sift_pin_win_refused((*p).win.cast()) > 0))
                    || u64::from(items) < SIFT_PAR_ITEMS_MIN
                {
                    elog_str(
                        PG_DEBUG1,
                        &format!(
                            "sift agg: {} granules replayed by the scan ({} refused, {} rows read)",
                            items,
                            sift_pin_win_refused((*p).win.cast()),
                            (*stats_ptr).rows
                        ),
                    )?;
                    return run_replay_from(&mut *p, 0);
                }
                let cx = c_try(|| sift_mem_allocset_create(mcxt_cur(), c"sift agg par".as_ptr()))?;
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
                let exec_res = (|| -> Result<bool, SiftError> {
                    let ar = c_try(|| {
                        sift_par_arenas_create(cx.cast(), nt as u32, sz.scratch, st, sz.work)
                    })?;
                    (*p).pending = palloc(size_of::<u32>() * (items as usize))?.cast();
                    (*p).job_of = palloc(size_of::<u32>() * (items as usize))?.cast();
                    let create_fn = sift_pg_base::guard::require_cb(kind.create, "create")?;
                    let mut err: CSiftErr = sift_pg_base::zero::FromZeros::new_zeroed();
                    (*p).op = c_try(|| {
                        create_fn(p, ar.cast(), sift_pin_win_rows((*p).win), &raw mut err)
                    })?
                    .cast();
                    if (*p).op.is_null() {
                        return Ok(false);
                    }
                    (*p).next_job = 0;
                    let mut ops = RUN_OPS;
                    if (*kind.ops).prepare.is_none() {
                        ops.prepare = None;
                    }
                    par_run_ring(nt as u32, (2 * nt) as u32, &ops, p, ar, (*p).index)
                })();
                drop(_old_mcxt);
                let done = match exec_res {
                    Err(e) => {
                        let _ = c_try(|| MemoryContextDelete(cx.cast()));
                        return Err(e);
                    }
                    Ok(d) => d,
                };
                if (*p).op.is_null() {
                    c_try(|| MemoryContextDelete(cx.cast()))?;
                    return run_replay_from(&mut *p, 0);
                }
                let folded = if done {
                    (*p).npending == 0 || op_partial_ptr(p)
                } else {
                    kind.drains
                };
                if !folded {
                    run_replay_from(&mut *p, 0)?;
                } else if !done || (*p).npending > 0 {
                    for &job in opt_slice((*p).pending, (*p).npending as usize) {
                        c_try(|| sift_pin_win_replay((*p).win, job))?;
                    }
                    run_replay_from(&mut *p, (*p).next_job)?;
                } else if let Some(done_fn) = kind.done {
                    c_try(|| done_fn(p))?;
                }
                let stats = &mut *stats_ptr;
                if folded && done {
                    for t in 0..(nt as usize) {
                        stats.rows += (*p).worker_rows(t);
                    }
                }
                let replayed = if folded {
                    (*p).npending + items - (*p).next_job
                } else {
                    items
                };
                if folded {
                    stats.grans_threaded += u64::from(items - replayed);
                }
                stats.grans_replayed += u64::from(replayed);
                let msg = if done && replayed == 0 {
                    format!(
                        "sift agg: {} granules on {} threads, folded by the threads",
                        items, nt
                    )
                } else {
                    format!(
                        "sift agg: {} granules on {} threads, {} replayed by the scan",
                        items, nt, replayed
                    )
                };
                elog_str(PG_DEBUG1, &msg)?;
                c_try(|| MemoryContextDelete(cx.cast()))
            })();
            let (win, pcx) = ((*p).win, (*p).cx.cast::<HostMemCtx>());
            let _ = c_try(|| {
                sift_pin_win_end(win.cast());
                MemoryContextDelete(pcx);
            });
            body_res
        });
    }
}
/* ---- 2. PAR_KIND_GROUP ---- */
fn grp_agg_words(a: &CSiftAggCall) -> i32 {
    sift_agg_exec::par::threads_pack::grp_agg_words(
        a.kind,
        a.arg.typid,
        a.fclause != 0,
        a.nxcols,
        a.arg.derive != 0,
        agg_exact_float(),
    )
}
unsafe fn grp_shape(sp: *const CSiftAggSpec, first: *const c_int, sh: *mut CParShape) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let (sp, sh) = (&*sp, &mut *sh);
            let mut has_ovf = false;
            if !sift_rs_par_grp_shape_core(sp, first, sh, &raw mut has_ovf) {
                return Ok(false);
            }
            let aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
            let mut ok = sp.topk > 0
                && !sp.having
                && !has_ovf
                && sp.topk <= SIFT_PAR_GROUP_TOPK_MAX
                && sp.ntopk >= 1;
            if ok {
                let met = i32::from(sp.topk_item[0].pos >= sp.nkeys);
                ok = sp.ntopk <= met + sp.nkeys;
                sh.gs.topk = sp.topk as u16;
                sh.gs.order = SIFT_PAR_GROUP_BY_KEY;
                if ok && met != 0 {
                    let it = &sp.topk_item[0];
                    if it.pos >= sp.nkeys + sp.naggs {
                        ok = false;
                    } else {
                        let a_idx = (it.pos - sp.nkeys) as usize;
                        let a = &aggs[a_idx];
                        let word: i32 = aggs[..a_idx].iter().map(grp_agg_words).sum();
                        if a.kind == sift_abi::agg::SAGG_COUNT_STAR {
                            sh.gs.order = 0;
                        } else if a.kind == sift_abi::agg::SAGG_COUNT {
                            sh.gs.order = (1 + word) as u8;
                        } else {
                            ok = false;
                        }
                        let ordering = ordering_op_properties(it.sortop)?;
                        sh.gs.desc =
                            ordering.is_some_and(|(_, _, strategy)| strategy == SIFT_CMP_GT);
                    }
                }
                let mut i = met;
                while ok && i < sp.ntopk {
                    let it = &sp.topk_item[i as usize];
                    let ordering = ordering_op_properties(it.sortop)?;
                    let key_idx = i - met;
                    let is_str = ((sh.gs.strs >> (key_idx as u32)) & 1) != 0;
                    if it.pos != key_idx
                        || !ordering.is_some_and(|(_, _, strategy)| strategy == SIFT_CMP_LT)
                        || it.nulls_first
                        || (is_str && !c_try(|| sift_collate_is_c(it.collid))?)
                    {
                        ok = false;
                    }
                    i += 1;
                }
            }
            if !ok {
                sh.gs.topk = 0;
                sh.gs.order = 0;
                sh.gs.desc = false;
                if sp.groups_est == 0 {
                    return Ok(false);
                }
            }
            sh.gs.nsum = sh.nsum as u8;
            Ok(sift_par_group_spec_holds(&raw const sh.gs))
        })
    }
}
unsafe fn grp_sizes(sh: *const CParShape, ge: u32, rows: u64, nt: c_int, sz: *mut CParSizes) {
    unsafe {
        let sh = &*sh;
        let gs = &sh.gs;
        let rec_sz = pgk_word_rec_size(gs, false) as u64;
        let slot_w = cmp_slot_words(u32::from(gs.nk) + (sh.nsum as u32) + 1);
        sift_rs_par_group_sizes(
            u32::from(gs.nk),
            sh.nsum as u32,
            u64::from(gs.strs),
            sh.nleaves,
            u32::from(gs.topk),
            rec_sz,
            slot_w,
            ge,
            rows,
            nt,
            sz,
        );
    }
}
unsafe extern "C" fn grp_fill(
    arg: *mut c_void,
    worker: c_int,
    lo: u32,
    _hi: u32,
    sc: *mut CSiftArena,
    out: *mut CParGroupBatch,
    err: *mut CSiftErr,
) -> bool {
    unsafe {
        let p = arg.cast::<CSiftAggParScan>();
        sift_rs_par_grp_fill(
            (*p).spec,
            &raw const (*p).sh,
            (*p).win,
            lo,
            sc,
            out,
            CSiftAggParScan::worker_rows_ptr(p, worker as usize),
            err,
        )
    }
}
unsafe extern "C" fn grp_emit(arg: *mut c_void, _w: c_int, row: *const CSiftParGroupRow) {
    sift_pg_base::ffi_catch_or!((), {
        unsafe {
            let p = arg.cast::<CSiftAggParScan>();
            let (sp, sh, row) = (&*(*p).spec, &(*p).sh, &*row);
            let mut key = [0i64; SIFT_AGG_MAX_KEYS];
            let mut str_in: [CSiftAggStrIn; SIFT_AGG_MAX_KEYS] =
                sift_pg_base::zero::FromZeros::new_zeroed();
            let mut nl = 0u64;
            let naggs = sp.naggs.max(0) as usize;
            let aggs = opt_slice(sp.agg, naggs);
            let accs = opt_slice_mut((*p).acc, naggs);
            if sh.nk == 1 && sh.gs.strs == 1 && !sh.gs.has_knulls {
                let mut m = 0usize;
                let s0 = row.str_vals[0];
                str_in[0] = CSiftAggStrIn {
                    p: s0.p,
                    len: s0.len,
                };
                if s0.len == SIFT_STR_NULL {
                    nl = 1;
                }
                for (a, dst) in aggs.iter().zip(accs.iter_mut()) {
                    *dst = sift_pg_base::zero::FromZeros::new_zeroed();
                    if a.kind == sift_abi::agg::SAGG_COUNT_STAR {
                        dst.n = row.count as i64;
                    } else if a.kind == sift_abi::agg::SAGG_COUNT {
                        dst.n = row.sum[m] as i64;
                        m += 1;
                    } else if a.kind == sift_abi::agg::SAGG_SUM || a.kind == sift_abi::agg::SAGG_AVG
                    {
                        if ((sh.gs.float_sums >> m) & 1) != 0 {
                            dst.n = row.sum[m] as i64;
                            dst.v0 = row.sum[m + 1];
                            dst.v1 = row.sum[m + 2] as i64;
                            dst.aux = row.sum[m + 3] as i64;
                            dst.fsum = true;
                            m += 4;
                        } else if ((sh.gs.wide_sums >> m) & 1) != 0 {
                            dst.v0 = row.sum[m];
                            dst.v1 = row.sum[m + 1] as i64;
                            dst.n = row.sum[m + 2] as i64;
                            m += 3;
                        } else {
                            dst.v0 = row.sum[m];
                            dst.v1 = if (dst.v0 as i64) < 0 { -1 } else { 0 };
                            dst.n = row.sum[m + 1] as i64;
                            m += 2;
                        }
                    } else {
                        dst.n = i64::from(row.sum[m] != 0);
                        dst.v0 = row.sum[m + 1];
                        m += 2;
                    }
                }
                sift_agg_group_fold_rec((*p).g, key.as_ptr(), str_in.as_ptr(), nl, (*p).acc);
                return;
            }
            let mut kinds = [0u32; SIFT_PAR_GROUP_MAX_SUM as usize];
            for (j, a) in aggs.iter().enumerate() {
                kinds[j] = a.kind;
            }
            nl = sift_rs_par_unpack_grp_emit(
                sh.nk,
                sh.gs.strs,
                sh.gs.has_knulls,
                sp.naggs,
                &kinds[..naggs],
                sh.gs.float_sums,
                sh.gs.wide_sums,
                row.key.as_ptr(),
                &row.str_vals[..sh.nk.max(0) as usize],
                row.count,
                &row.sum[..sh.nsum.max(0) as usize],
                sh.nsum,
                key.as_mut_ptr(),
                &mut str_in[..sh.nk.max(0) as usize],
                accs,
            );
            sift_agg_group_fold_rec((*p).g, key.as_ptr(), str_in.as_ptr(), nl, (*p).acc);
        }
    })
}
unsafe fn grp_create(
    p: *mut CSiftAggParScan,
    ar: *mut CSiftParArenas,
    rows: u64,
    err: *mut CSiftErr,
) -> *mut c_void {
    unsafe {
        let stats = &*(*p).stats.cast::<CSiftAggScanStats>();
        if (*p).sh.gs.topk > 0
            && (stats.rows > 0
                || stats.grans_preagg > 0
                || sift_pin_win_refused((*p).win.cast()) > 0)
        {
            return ptr::null_mut();
        }
        let hk = crate::par::group::CSiftParGroupHooks {
            fill: Some(grp_fill),
            emit: Some(grp_emit),
            overflow: None,
            arg: p.cast(),
        };
        sift_par_group_create(
            ar.cast(),
            &raw const (*p).sh.gs,
            (*(*p).spec).groups_est > SIFT_PAR_GROUP_LOW,
            rows,
            &raw const hk,
            err,
        )
        .cast()
    }
}
pub static PAR_KIND_GROUP: CParKind = CParKind {
    shape: Some(grp_shape),
    sizes: Some(grp_sizes),
    create: Some(grp_create),
    ops: &raw const sift_par_group_ops,
    setup: None,
    skip: None,
    done: None,
    partial: None,
    drains: true,
    merges: true,
};
