//! Backend compute-thread scan driver (`SiftAggParScan`) and `par_kind_group`
//! (replaces Part 1 of `src/host_pg/agg_exec_par_threads.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::agg::SIFT_STR_NULL;
use sift_host::SiftError;

use crate::agg::exec::abi::agg::CSiftParArenas;
use crate::agg::exec::abi::spec::{
    CSiftAggCall, CSiftAggScanStats, CSiftAggSpec, SIFT_AGG_MAX_KEYS,
};
use crate::agg::exec::group::abi::CSiftAggGroup;
use crate::agg::exec::group::cmp::CSiftArena;
use crate::agg::exec::group::rec::{
    CSiftAggAccIn, CSiftAggStrIn, sift_agg_group_bulk_begin, sift_agg_group_bulk_end,
};
use crate::agg::exec::par::group::CSiftParGroupBatch as CParGroupBatch;
use crate::agg::exec::par::group_key::{
    CSiftParGroupRow, pgk_word_rec_size, sift_par_group_spec_holds,
};
use crate::agg::exec::par::group_p2::{
    sift_par_group_create, sift_par_group_ops, sift_par_group_records,
};
use crate::agg::exec::par::kinds::{CParKind, CSiftAggParScan, par_kind_distinct, par_kind_rows};
use crate::agg::exec::par::rows::CSiftParOps;
use crate::agg::exec::par::run::{CParShape, sift_rs_par_grp_shape_core};
use crate::agg::exec::par::run_fill::sift_rs_par_grp_fill;
use crate::agg::exec::par::threads::{
    sift_rs_par_add_leaf, sift_rs_par_grp_agg_words, sift_rs_par_unpack_grp_emit,
};
use crate::agg::exec::par::tseries::CSiftErr;
use crate::agg::exec::par::wordsink::SIFT_PAR_GROUP_MAX_SUM;
use crate::r3_apv_ffi::par_compute::{CParSizes, sift_rs_par_arenas_size, sift_rs_par_group_sizes};
use crate::r3_csys_ffi::par_pool::sift_par_pool_threads;

use crate::agg::exec::abi::{
    par::{
        PG_DEBUG1, SIFT_CMP_GT, SIFT_CMP_LT, SIFT_PAR_GROUP_BY_KEY, SIFT_PAR_GROUP_LOW,
        SIFT_PAR_GROUP_TOPK_MAX, SIFT_PAR_ITEMS_MIN, SIFT_PAR_RING,
    },
    win_topn::{CParQual, CSiftParCfg},
};
use crate::agg::exec::par::pin::par_quals_of;
use crate::{
    abi::externs::MemoryContextDelete,
    agg::exec::abi::{
        entry::sift_agg_group_fold_rec,
        pg_leaves::{
            agg_exact_float, c_try, elog_str, fast, get_ordering_op_properties, invariant_check,
            list_len, mcxt_alloc, mcxt_alloc0, mcxt_cur, mcxt_switch, p_u64, palloc, pwt_pg_entry,
            sift_collate_is_c,
        },
    },
    f2::storage::root::scan::{
        pin_slot::{sift_pin_win_end, sift_pin_win_replay},
        pin_win::{
            sift_pin_win_feed, sift_pin_win_items, sift_pin_win_new, sift_pin_win_refused,
            sift_pin_win_release, sift_pin_win_rows,
        },
    },
    sys::crt::host::{
        par_host::{sift_par_arenas_create, sift_par_run},
        runtime_ext::sift_mem_allocset_create,
    },
};

#[inline]
const fn cmp_slot_words(n: u32) -> u64 {
    // Mirrors `cmp_slot_words` in `agg/group/cmp.h`: (1 + n) rounded to 8-byte words.
    (n as u64) + 1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn par_add_leaf(sh: *mut CParShape, leaf: c_int, codes: bool) -> c_int {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let r = sift_rs_par_add_leaf(
                (*sh).leaf,
                (*sh).codes,
                &raw mut (*sh).nleaves,
                (*sh).leaf_cap,
                leaf,
                codes,
            );
            invariant_check(r != -2, "parallel scan: more leaves than relation columns")?;
            Ok(r)
        })
    }
}

unsafe fn shape_of(
    sp: *const CSiftAggSpec,
    first: *const c_int,
    sh: *mut CParShape,
    base: *const CParShape,
    quals: *mut CParQual,
) -> bool {
    // SAFETY: tries `par_kind_group`, `par_kind_distinct`, `par_kind_rows` in order.
    unsafe {
        if (*sp).nparts != 0
            || !(*sp).ext.is_null()
            || !(*sp).jsonqual.is_null()
            || !(*sp).jmembers.is_null()
            || (*sp).text_indexoid != 0
            || !(*sp).pgexpr.is_null()
        {
            return false;
        }
        let kinds: [*const CParKind; 3] = [
            &raw const par_kind_group,
            &raw const par_kind_distinct,
            &raw const par_kind_rows,
        ];
        for kind in kinds {
            ptr::copy_nonoverlapping(base, sh, 1);
            (*sh).kind = kind.cast();
            let shape_fn = (*kind).shape.unwrap_or_else(|| unreachable!());
            if shape_fn(sp, first, sh) && par_quals_of(sp, first, sh, quals) {
                return true;
            }
        }
        false
    }
}

unsafe fn fit_threads(
    sh: *const CParShape,
    ge: u32,
    rows: u64,
    mt: c_int,
    sz: *mut CParSizes,
    st: *mut usize,
) -> c_int {
    // SAFETY: queries `sh->kind->sizes` down from `mt..=2`.
    unsafe {
        let kind = &*(*sh).kind.cast::<CParKind>();
        let sizes_fn = kind.sizes.unwrap_or_else(|| unreachable!());
        let mut n = mt;
        while n >= 2 {
            sizes_fn(sh, ge, rows, n, sz);
            if sift_rs_par_arenas_size(n, sz, st) {
                return n;
            }
            n -= 1;
        }
        0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_wanted(sp: *const CSiftAggSpec) -> bool {
    // SAFETY: checks whether `sp` qualifies for backend compute threads.
    unsafe {
        let mut base: CParShape = core::mem::zeroed();
        base.table = (*sp).is_table;
        let mut sh: CParShape = core::mem::zeroed();
        let mut sz: CParSizes = core::mem::zeroed();
        let mut st = 0usize;
        shape_of(
            sp,
            ptr::null(),
            &raw mut sh,
            &raw const base,
            ptr::null_mut(),
        ) && fit_threads(
            &raw const sh,
            (*sp).groups_est,
            0,
            sift_par_pool_threads(),
            &raw mut sz,
            &raw mut st,
        ) >= 2
    }
}

/* ---- SiftParOps callbacks for SiftAggParScan ---- */

#[inline]
unsafe fn scan_kind(p: *const CSiftAggParScan) -> &'static CParKind {
    // SAFETY: `p->sh.kind` points to a static `CParKind`.
    unsafe { &*(*p).sh.kind.cast::<CParKind>() }
}

unsafe fn op_partial(p: *const CSiftAggParScan) -> bool {
    // SAFETY: checks pending count and kind capabilities.
    unsafe {
        let k = scan_kind(p);
        (*p).npending > 0 && (k.drains || k.partial.is_some())
    }
}

unsafe extern "C" fn op_feed(vp: *mut c_void, it: u32) -> bool {
    // SAFETY: leader-thread feed callback.
    unsafe {
        let p = &mut *vp.cast::<CSiftAggParScan>();
        let k = scan_kind(p);
        let jobs = sift_pin_win_items(p.win);
        let mut job = p.next_job;
        if let Some(skip_fn) = k.skip {
            while job < jobs && skip_fn(p, job) {
                job += 1;
            }
        }
        p.next_job = (job + 1).min(jobs);
        if job >= jobs {
            return false;
        }
        *p.job_of.add(it as usize) = job;
        sift_pin_win_feed(p.win.cast(), it, job)
    }
}

unsafe extern "C" fn op_rel(vp: *mut c_void, it: u32) {
    // SAFETY: leader-thread release callback.
    unsafe { sift_pin_win_release(((*vp.cast::<CSiftAggParScan>()).win).cast(), it) };
}

unsafe extern "C" fn op_fb(vp: *mut c_void, it: u32) {
    // SAFETY: leader-thread fallback callback.
    unsafe {
        let p = &mut *vp.cast::<CSiftAggParScan>();
        let job = *p.job_of.add(it as usize);
        *p.pending.add(p.npending as usize) = job;
        p.npending += 1;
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
    // SAFETY: worker-thread phase 1.
    unsafe {
        let p = &*vp.cast::<CSiftAggParScan>();
        ((*scan_kind(p).ops).phase1.unwrap_or_else(|| unreachable!()))(p.op, t, l, h, s, d, e)
    }
}

unsafe extern "C" fn op_prep(vp: *mut c_void, t: c_int, e: *mut CSiftErr) -> bool {
    // SAFETY: worker-thread prepare.
    unsafe {
        let p = &*vp.cast::<CSiftAggParScan>();
        ((*scan_kind(p).ops)
            .prepare
            .unwrap_or_else(|| unreachable!()))(p.op, t, e)
    }
}

unsafe extern "C" fn op_seal(vp: *mut c_void, np: *mut u32, e: *mut CSiftErr) -> bool {
    // SAFETY: leader-thread seal.
    unsafe {
        let p = vp.cast::<CSiftAggParScan>();
        *np = 0;
        if op_partial(p) {
            return true;
        }
        match (*scan_kind(p).ops).seal {
            None => true,
            Some(f) => f((*p).op, np, e),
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
    // SAFETY: worker-thread phase 2.
    unsafe {
        let p = &*vp.cast::<CSiftAggParScan>();
        ((*scan_kind(p).ops).phase2.unwrap_or_else(|| unreachable!()))(p.op, t, pt, w, e)
    }
}

unsafe extern "C" fn op_fin(vp: *mut c_void) {
    // SAFETY: leader-thread finish.
    unsafe {
        let p = vp.cast::<CSiftAggParScan>();
        let k = scan_kind(p);
        (*p).finishing = true;
        if op_partial(p) {
            if let Some(part_fn) = k.partial {
                part_fn(p);
            } else {
                ((*k.ops).overflow_drain.unwrap_or_else(|| unreachable!()))(
                    (*p).op,
                    ptr::null(),
                    0,
                );
            }
            return;
        }
        let is_group = ptr::eq(k as *const CParKind, &raw const par_kind_group);
        if is_group
            && (*p).sh.gs.topk == 0
            && (*p).sh.gs.strs == 0
            && (*(*p).spec).topk == 0
            && sift_agg_group_bulk_begin((*p).g.cast(), sift_par_group_records((*p).op))
        {
            ((*k.ops).finish.unwrap_or_else(|| unreachable!()))((*p).op);
            sift_agg_group_bulk_end((*p).g.cast());
        } else if let Some(fin_fn) = (*k.ops).finish {
            fin_fn((*p).op);
        }
    }
}

unsafe extern "C" fn op_ovf(vp: *mut c_void, l: *const c_void, nl: u32) {
    // SAFETY: leader-thread overflow drain.
    unsafe {
        let p = vp.cast::<CSiftAggParScan>();
        let k = scan_kind(p);
        if k.drains {
            ((*k.ops).overflow_drain.unwrap_or_else(|| unreachable!()))((*p).op, l, nl);
        }
    }
}

static RUN_OPS: CSiftParOps = CSiftParOps {
    feed_slot: op_feed as *const c_void,
    release_slot: op_rel as *const c_void,
    may_feed: ptr::null(),
    release_emits: false,
    _pad: [0; 7],
    fallback_item: op_fb as *const c_void,
    phase1: Some(op_p1),
    prepare: Some(op_prep),
    seal: Some(op_seal),
    phase2: Some(op_p2),
    finish: Some(op_fin),
    overflow_drain: Some(op_ovf),
};

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_begin(
    spec: *const CSiftAggSpec,
    g: *mut CSiftAggGroup,
    rows: *mut c_void,
    st: *mut CSiftAggScanStats,
    first: *const c_int,
    idx: *mut c_void,
    snap: *mut c_void,
    ok: *const c_void,
    parg: *mut c_void,
) -> *mut CSiftAggParScan {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let pool = sift_par_pool_threads();
            if pool < 2 || (*spec).rows != !rows.is_null() || g.is_null() == rows.is_null() {
                return Ok(ptr::null_mut());
            }
            let nq = list_len((*spec).vqual);
            let natts = fast(14, p_u64(idx), 0, 0) as i32;
            let cx = c_try(|| {
                sift_mem_allocset_create(mcxt_cur().cast(), c"sift agg par scan".as_ptr())
            })?;
            let p = mcxt_alloc0(cx.cast(), size_of::<CSiftAggParScan>())?.cast::<CSiftAggParScan>();
            let mut base: CParShape = core::mem::zeroed();
            base.table = (*spec).is_table;
            base.leaf_cap = natts;
            base.leaf = mcxt_alloc(cx.cast(), (natts as usize) * size_of::<c_int>())?.cast();
            base.codes = mcxt_alloc(cx.cast(), natts as usize)?.cast();
            let quals = if nq > 0 {
                mcxt_alloc(cx.cast(), (nq as usize) * size_of::<CParQual>())?.cast::<CParQual>()
            } else {
                ptr::null_mut()
            };
            let mut sz: CParSizes = core::mem::zeroed();
            let mut state = 0usize;
            if !shape_of(spec, first, &raw mut (*p).sh, &raw const base, quals)
                || fit_threads(
                    &raw const (*p).sh,
                    (*spec).groups_est,
                    0,
                    pool,
                    &raw mut sz,
                    &raw mut state,
                ) < 2
            {
                c_try(|| MemoryContextDelete(cx.cast()))?;
                return Ok(ptr::null_mut());
            }
            (*p).cx = cx.cast();
            (*p).acc = if (*spec).naggs > 0 {
                mcxt_alloc(
                    cx.cast(),
                    ((*spec).naggs as usize) * size_of::<CSiftAggAccIn>(),
                )?
                .cast()
            } else {
                ptr::null_mut()
            };
            (*p).spec = spec;
            (*p).g = g;
            (*p).rows = rows;
            (*p).stats = st.cast();
            (*p).index = idx;
            (*p).win = c_try(|| {
                sift_pin_win_new(
                    idx,
                    snap,
                    (*p).sh.leaf,
                    (*p).sh.nleaves,
                    (2 * pool) as u32,
                    ok,
                    parg,
                )
            })?
            .cast();
            if let Some(setup_fn) = scan_kind(p).setup {
                c_try(|| setup_fn(p))?;
            }
            Ok(p)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_window(p: *mut CSiftAggParScan) -> *mut c_void {
    // SAFETY: `p` is valid.
    unsafe { (*p).win }
}

unsafe fn run_replay_from(p: *mut CSiftAggParScan, first: u32) -> Result<(), SiftError> {
    // SAFETY: replays handed-over granules from `first..items`.
    unsafe {
        let items = sift_pin_win_items((*p).win);
        for j in first..items {
            let win = (*p).win;
            c_try(|| sift_pin_win_replay(win.cast(), j))?;
        }
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_end(p: *mut CSiftAggParScan) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let items = sift_pin_win_items((*p).win);
            let mt = sift_par_pool_threads().min((items.max(1)) as i32);
            let mut sz: CParSizes = core::mem::zeroed();
            let mut st = 0usize;
            let stats = (*p).stats.cast::<CSiftAggScanStats>();
            let body_res = (|| -> Result<(), SiftError> {
                if items == 0 {
                    return Ok(());
                }
                let kind = scan_kind(p);
                let nt = fit_threads(
                    &raw const (*p).sh,
                    (*(*p).spec).groups_est,
                    sift_pin_win_rows((*p).win),
                    mt,
                    &raw mut sz,
                    &raw mut st,
                );
                if (!kind.merges
                    && ((*stats).rows > 0
                        || (*stats).grans_preagg > 0
                        || sift_pin_win_refused((*p).win) > 0))
                    || u64::from(items) < SIFT_PAR_ITEMS_MIN
                    || nt < 2
                {
                    elog_str(
                        PG_DEBUG1,
                        &format!(
                            "sift agg: {} granules replayed by the scan ({} refused, {} rows read)",
                            items,
                            sift_pin_win_refused((*p).win),
                            (*stats).rows
                        ),
                    )?;
                    run_replay_from(p, 0)?;
                    return Ok(());
                }
                let cx = c_try(|| {
                    sift_mem_allocset_create(mcxt_cur().cast(), c"sift agg par".as_ptr())
                })?;
                let old = mcxt_switch(cx.cast());
                let exec_res = (|| -> Result<bool, SiftError> {
                    let ar =
                        c_try(|| sift_par_arenas_create(cx, nt as u32, sz.scratch, st, sz.work))?;
                    (*p).pending = palloc(size_of::<u32>() * (items as usize))?.cast();
                    (*p).job_of = palloc(size_of::<u32>() * (items as usize))?.cast();
                    let create_fn = kind.create.unwrap_or_else(|| unreachable!());
                    let mut err: CSiftErr = core::mem::zeroed();
                    (*p).op = c_try(|| {
                        create_fn(p, ar.cast(), sift_pin_win_rows((*p).win), &raw mut err)
                    })?;
                    if (*p).op.is_null() {
                        return Ok(false);
                    }
                    (*p).next_job = 0;
                    let mut ops = RUN_OPS;
                    if (*kind.ops).prepare.is_none() {
                        ops.prepare = None;
                    }
                    let cfg = CSiftParCfg {
                        mode: SIFT_PAR_RING,
                        nthreads: nt as u32,
                        items: 0,
                        ring_slots: (2 * nt) as u32,
                    };
                    let idx = (*p).index;
                    c_try(|| {
                        sift_par_run(
                            (&raw const cfg).cast(),
                            (&raw const ops).cast(),
                            p.cast(),
                            ar,
                            idx,
                        )
                    })
                })();
                mcxt_switch(old);
                let done = match exec_res {
                    Err(e) => {
                        let _ = c_try(|| MemoryContextDelete(cx.cast()));
                        return Err(e);
                    }
                    Ok(d) => d,
                };
                if (*p).op.is_null() {
                    c_try(|| MemoryContextDelete(cx.cast()))?;
                    run_replay_from(p, 0)?;
                    return Ok(());
                }
                let folded = if done {
                    (*p).npending == 0 || op_partial(p)
                } else {
                    kind.drains
                };
                if !folded {
                    run_replay_from(p, 0)?;
                } else if !done || (*p).npending > 0 {
                    for i in 0..((*p).npending as usize) {
                        let job = *(*p).pending.add(i);
                        let win = (*p).win;
                        c_try(|| sift_pin_win_replay(win.cast(), job))?;
                    }
                    run_replay_from(p, (*p).next_job)?;
                } else if let Some(done_fn) = kind.done {
                    c_try(|| done_fn(p))?;
                }
                if folded && done {
                    for t in 0..(nt as usize) {
                        (*stats).rows += (*p).worker_rows(t);
                    }
                }
                let replayed = if folded {
                    (*p).npending + items - (*p).next_job
                } else {
                    items
                };
                if folded {
                    (*stats).grans_threaded += u64::from(items - replayed);
                }
                (*stats).grans_replayed += u64::from(replayed);
                if done && replayed == 0 {
                    elog_str(
                        PG_DEBUG1,
                        &format!(
                            "sift agg: {} granules on {} threads, folded by the threads",
                            items, nt
                        ),
                    )?;
                } else {
                    elog_str(
                        PG_DEBUG1,
                        &format!(
                            "sift agg: {} granules on {} threads, {} replayed by the scan",
                            items, nt, replayed
                        ),
                    )?;
                }
                c_try(|| MemoryContextDelete(cx.cast()))
            })();
            let win = (*p).win;
            let pcx = (*p).cx.cast::<HostMemCtx>();
            let _ = c_try(|| {
                sift_pin_win_end(win.cast());
                MemoryContextDelete(pcx.cast());
            });
            body_res
        });
    }
}

/* ---- 2. par_kind_group ---- */

unsafe fn grp_agg_words(a: *const CSiftAggCall) -> i32 {
    // SAFETY: reads `a` and `sift_agg_exact_float`.
    unsafe {
        sift_rs_par_grp_agg_words(
            (*a).kind,
            (*a).arg.typid,
            (*a).fclause != 0,
            (*a).nxcols,
            (*a).arg.derive != 0,
            agg_exact_float(),
        )
    }
}

unsafe extern "C" fn grp_shape(
    sp: *const CSiftAggSpec,
    first: *const c_int,
    sh: *mut CParShape,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let mut has_ovf = false;
            if !sift_rs_par_grp_shape_core(sp, first, sh, &raw mut has_ovf) {
                return Ok(false);
            }
            if (*sp).topk > 0
                && !(*sp).having
                && !has_ovf
                && (*sp).topk <= SIFT_PAR_GROUP_TOPK_MAX
                && (*sp).ntopk >= 1
            {
                let met = i32::from((*sp).topk_item[0].pos >= (*sp).nkeys);
                let mut ok = (*sp).ntopk <= met + (*sp).nkeys;
                (*sh).gs.topk = (*sp).topk as u16;
                (*sh).gs.order = SIFT_PAR_GROUP_BY_KEY;
                if ok && met != 0 {
                    let it = &(*sp).topk_item[0];
                    if it.pos >= (*sp).nkeys + (*sp).naggs {
                        ok = false;
                    } else {
                        let a_idx = (it.pos - (*sp).nkeys) as usize;
                        let a = &*(*sp).agg.add(a_idx);
                        let mut word = 0i32;
                        for j in 0..a_idx {
                            word += grp_agg_words((*sp).agg.add(j));
                        }
                        if a.kind == sift_abi::agg::SAGG_COUNT_STAR {
                            (*sh).gs.order = 0;
                        } else if a.kind == sift_abi::agg::SAGG_COUNT {
                            (*sh).gs.order = (1 + word) as u8;
                        } else {
                            ok = false;
                        }
                        let mut of = 0u32;
                        let mut oi = 0u32;
                        let mut cs = 0i16;
                        let sop = it.sortop;
                        let _ = c_try(|| {
                            get_ordering_op_properties(sop, &raw mut of, &raw mut oi, &raw mut cs)
                        })?;
                        (*sh).gs.desc = i32::from(cs) == SIFT_CMP_GT;
                    }
                }
                let mut i = met;
                while ok && i < (*sp).ntopk {
                    let it = &(*sp).topk_item[i as usize];
                    let mut of = 0u32;
                    let mut oi = 0u32;
                    let mut cs = 0i16;
                    let sop = it.sortop;
                    let _ = c_try(|| {
                        get_ordering_op_properties(sop, &raw mut of, &raw mut oi, &raw mut cs)
                    })?;
                    let key_idx = i - met;
                    let is_str = (((*sh).gs.strs >> (key_idx as u32)) & 1) != 0;
                    if it.pos != key_idx
                        || i32::from(cs) != SIFT_CMP_LT
                        || it.nulls_first
                        || (is_str && !c_try(|| sift_collate_is_c(it.collid))?)
                    {
                        ok = false;
                    }
                    i += 1;
                }
                if !ok {
                    (*sh).gs.topk = 0;
                    (*sh).gs.order = 0;
                    (*sh).gs.desc = false;
                    if (*sp).groups_est == 0 {
                        return Ok(false);
                    }
                }
            } else {
                (*sh).gs.topk = 0;
                (*sh).gs.order = 0;
                (*sh).gs.desc = false;
                if (*sp).groups_est == 0 {
                    return Ok(false);
                }
            }
            (*sh).gs.nsum = (*sh).nsum as u8;
            Ok(sift_par_group_spec_holds(&raw const (*sh).gs))
        })
    }
}

unsafe extern "C" fn grp_sizes(
    sh: *const CParShape,
    ge: u32,
    rows: u64,
    nt: c_int,
    sz: *mut CParSizes,
) {
    // SAFETY: computes group arena sizes.
    unsafe {
        let gs = &(*sh).gs;
        let rec_sz = pgk_word_rec_size(gs, false) as u64;
        let slot_w = cmp_slot_words(u32::from(gs.nk) + ((*sh).nsum as u32) + 1);
        sift_rs_par_group_sizes(
            u32::from(gs.nk),
            (*sh).nsum as u32,
            u64::from(gs.strs),
            (*sh).nleaves,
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
    // SAFETY: worker-thread pure Rust group fill.
    unsafe {
        let p = &mut *arg.cast::<CSiftAggParScan>();
        sift_rs_par_grp_fill(
            p.spec,
            &raw const p.sh,
            p.win,
            lo,
            sc,
            out.cast(),
            p.worker_rows_mut(worker as usize),
            err,
        )
    }
}

unsafe extern "C" fn grp_emit(arg: *mut c_void, _w: c_int, row: *const CSiftParGroupRow) {
    // SAFETY: runs on leader thread.
    unsafe {
        let p = &mut *arg.cast::<CSiftAggParScan>();
        let sp = &*p.spec;
        let sh = &p.sh;
        let mut key = [0i64; SIFT_AGG_MAX_KEYS];
        let mut str_in: [CSiftAggStrIn; SIFT_AGG_MAX_KEYS] = core::mem::zeroed();
        let mut nl = 0u64;
        if sh.nk == 1 && sh.gs.strs == 1 && !sh.gs.has_knulls {
            let mut m = 0usize;
            let s0 = (*row).str_vals[0];
            str_in[0] = CSiftAggStrIn {
                p: s0.p.cast(),
                len: s0.len,
            };
            if s0.len == SIFT_STR_NULL {
                nl = 1;
            }
            for j in 0..(sp.naggs as usize) {
                let a = &*sp.agg.add(j);
                let dst = &mut *p.acc.add(j);
                *dst = core::mem::zeroed();
                if a.kind == sift_abi::agg::SAGG_COUNT_STAR {
                    dst.n = (*row).count as i64;
                } else if a.kind == sift_abi::agg::SAGG_COUNT {
                    dst.n = (*row).sum[m] as i64;
                    m += 1;
                } else if a.kind == sift_abi::agg::SAGG_SUM || a.kind == sift_abi::agg::SAGG_AVG {
                    if ((sh.gs.float_sums >> m) & 1) != 0 {
                        dst.n = (*row).sum[m] as i64;
                        dst.v0 = (*row).sum[m + 1];
                        dst.v1 = (*row).sum[m + 2] as i64;
                        dst.aux = (*row).sum[m + 3] as i64;
                        dst.fsum = true;
                        m += 4;
                    } else if ((sh.gs.wide_sums >> m) & 1) != 0 {
                        dst.v0 = (*row).sum[m];
                        dst.v1 = (*row).sum[m + 1] as i64;
                        dst.n = (*row).sum[m + 2] as i64;
                        m += 3;
                    } else {
                        dst.v0 = (*row).sum[m];
                        dst.v1 = if (dst.v0 as i64) < 0 { -1 } else { 0 };
                        dst.n = (*row).sum[m + 1] as i64;
                        m += 2;
                    }
                } else {
                    dst.n = i64::from((*row).sum[m] != 0);
                    dst.v0 = (*row).sum[m + 1];
                    m += 2;
                }
            }
            sift_agg_group_fold_rec(p.g, key.as_ptr(), str_in.as_ptr(), nl, p.acc);
            return;
        }
        let mut kinds = [0u32; SIFT_PAR_GROUP_MAX_SUM as usize];
        for j in 0..(sp.naggs as usize) {
            kinds[j] = (*sp.agg.add(j)).kind;
        }
        nl = sift_rs_par_unpack_grp_emit(
            sh.nk,
            sh.gs.strs,
            sh.gs.has_knulls,
            sp.naggs,
            kinds.as_ptr(),
            sh.gs.float_sums,
            sh.gs.wide_sums,
            (*row).key.as_ptr(),
            (*row).str_vals.as_ptr().cast(),
            (*row).count,
            (*row).sum.as_ptr(),
            sh.nsum,
            key.as_mut_ptr(),
            str_in.as_mut_ptr(),
            p.acc,
        );
        sift_agg_group_fold_rec(p.g, key.as_ptr(), str_in.as_ptr(), nl, p.acc);
    }
}

unsafe extern "C" fn grp_create(
    p: *mut CSiftAggParScan,
    ar: *mut CSiftParArenas,
    rows: u64,
    err: *mut CSiftErr,
) -> *mut c_void {
    // SAFETY: creates `SiftParGroup` operator.
    unsafe {
        let stats = (*p).stats.cast::<CSiftAggScanStats>();
        if (*p).sh.gs.topk > 0
            && ((*stats).rows > 0
                || (*stats).grans_preagg > 0
                || sift_pin_win_refused((*p).win) > 0)
        {
            return ptr::null_mut();
        }
        let hk = crate::agg::exec::par::group::CSiftParGroupHooks {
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
    }
}

#[unsafe(no_mangle)]
pub static par_kind_group: CParKind = CParKind {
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
