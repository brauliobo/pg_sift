//! Rust orchestration for BM25 CustomScan startup, DSM setup, prefetch ring,
//! visibility/rank/count dispatch, and Keyed hitspill/filter/rank steps.
//!
//! Replaces ~400 C LOC formerly in `src/host_pg/bm25_pg_a_scan.c` and
//! `src/host_pg/bm25_pg_a_fb.c`.

use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25::eval::{
    sift_plan_set_attrs, sift_plan_set_filter, sift_plan_stats, sift_state_close,
};
use crate::bm25::eval_abi::{
    CSiftGroupCounts, CSiftIndexState, CSiftMatchIter, CSiftPageMatch, CSiftPlan,
};
use crate::bm25::eval_api::{
    sift_dir_export, sift_eval_count_grouped, sift_eval_count_ranges, sift_iter_begin,
    sift_iter_next, sift_plan_docs, sift_plan_export, sift_state_open, sift_state_open_dir,
};
use crate::bm25::host::{
    r3_host_mcxt_delete, r3_host_mcxt_reset, r3_host_mcxt_switch, r3_host_pfree,
};
use crate::bm25::host_ops::eval_ops::{
    r3_eval_dir_read, r3_eval_vis_filter_page, r3_eval_vis_sb_mask, r3_rank_work_mem_kb,
};
use crate::bm25::iter::{sift_iter_end, sift_iter_ranges};
use crate::bm25::par_api::{
    CSiftPar, sift_par_estimate, sift_par_filter_attach, sift_par_filter_claim,
    sift_par_filter_publish, sift_par_get_bind, sift_par_init, sift_par_next_range,
    sift_par_reinit, sift_par_set_bind,
};
use crate::bm25::pg_a::guarded_status;
use crate::bm25::pg_a::host_a::Bm25aCall;
use crate::bm25::pg_a::host_b::Bm25aScanStats;
use crate::bm25::pg_a::host_ext_a::{bm25a_leaf_cscan, bm25a_leaf_fb};
use crate::bm25::pg_a::ranges_exec::check_st;
use crate::bm25::pg_cache_api::{
    CSiftHitSpill, sift_hitspill_begin, sift_hitspill_end, sift_hitspill_finish,
    sift_hitspill_next, sift_hitspill_put,
};
use crate::bm25::rank_api::{
    R3RankHandle, sift_rank_begin, sift_rank_end, sift_rank_feedback, sift_rank_group_floor,
    sift_rank_max_score, sift_rank_next, sift_rank_parallel, sift_rank_reopen, sift_rank_ties,
};
use crate::bm25::seg_abi::{CItemPointerData, SIFT_SB_PAGES, SIFT_SB_SHIFT};
use crate::bm25::wbind::scoring::sift_shared_dir;
use crate::flip1_bm25::phrase_api::{sift_plan_eval_doc, sift_plan_recheck_needed};
use crate::flip7_core_root::filter::{SiftFilter, sift_filter_add_page, sift_filter_create};

pub(crate) use crate::bm25::consts::{SIFT_ATTR_MAXCOLS, SIFT_MODE_RANKED, SIFT_MODE_UNORDERED};
const PREFETCH_PAGES: usize = 16;
const PREFETCH_GAP: u32 = 8;

/// C-ABI prefix of `CScanPg` in `src/host_pg/bm25_pg_a_scan.h`.
#[repr(C)]
pub(crate) struct CScanHead {
    pub st: *mut CSiftIndexState,
    pub plan: *mut CSiftPlan,
    pub filter: *mut SiftFilter,
    pub kfilter: *mut SiftFilter,
    pub rank: *mut R3RankHandle,
    pub it: *mut CSiftMatchIter,
    pub ktie_in: *mut CSiftHitSpill,
    pub kties: *mut CSiftHitSpill,
    pub heap: *mut c_void,
    pub index: *mut c_void,
    pub heapslot: *mut c_void,
    pub kcache_rs: *mut c_void,
    pub cxt: *mut c_void,
    pub tmpcx: *mut c_void,
    pub kcx: *mut c_void,
    pub group_floor: *mut f32,
    pub vis_ptr: *mut c_void,
    pub par_ptr: *mut CSiftPar,
    pub bitmap: *mut c_void,
    pub quals: *mut c_void,
    pub attr_ptr: *mut c_void,
    pub vcb: Option<
        unsafe extern "C" fn(*mut c_void, *mut CItemPointerData, bool, *mut *mut c_void) -> bool,
    >,
    pub varg: *mut c_void,
    pub ncols: c_int,
    pub ngcols: c_int,
    pub nkeys: c_int,
    pub nattr: c_int,
    pub nattr_base: c_int,
    pub vis_open: bool,
    pub has_attr_param: bool,
    pub heap_is_pg_heap: bool,
    pub kincluded: bool,
    pub gcol: [c_int; SIFT_ATTR_MAXCOLS],
    pub ahead_pos: c_int,
    pub ahead_n: c_int,
    pub ahead_blk: u32,
    pub ahead_done: bool,
    pub ahead: [CSiftPageMatch; PREFETCH_PAGES],
}

unsafe extern "C" {
    fn bm25a_csc_verify_kept(
        arg: *mut c_void,
        tid: *mut CItemPointerData,
        wd: bool,
        doc: *mut *mut c_void,
    ) -> bool;
    fn bm25a_csc_group_verify(
        arg: *mut c_void,
        tid: *mut CItemPointerData,
        wd: bool,
        doc: *mut *mut c_void,
        ks: *mut i64,
        nm: *mut u8,
    ) -> bool;
}

#[inline]
unsafe fn csc_op20(sub: i64, fill: impl FnOnce(&mut Bm25aCall)) -> Bm25aCall {
    let mut a = Bm25aCall::default();
    a.i[0] = sub;
    fill(&mut a);
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `bm25a_leaf_cscan(20, ...)` is a `SIFT_HOST_TRY`-guarded leaf.
    let st = unsafe { bm25a_leaf_cscan(20, &mut a, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_st(st, &eb) };
    a
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cscan_start_op_rs(
    op: c_int,
    pg_handles: *mut c_void,
    mode: c_int,
    k: i64,
    ties: bool,
    nkeys: c_int,
    need_max: bool,
    verify_cb: Option<
        unsafe extern "C" fn(*mut c_void, *const c_void, bool, *mut *mut c_void) -> bool,
    >,
    verify_arg: *mut c_void,
    empty_io: *mut bool,
    need_heap_out: *mut bool,
    max_score_out: *mut f32,
    plan_docs_out: *mut f64,
    stats_out: *mut Bm25aScanStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `SIFT_HOST_TRY` with zero live `Drop` locals.
    unsafe {
        guarded_status(err, || {
            let h = &mut *pg_handles.cast::<CScanHead>();
            if op == 0 {
                let par = &mut *h.par_ptr;
                if par.sh.is_null() {
                    h.filter = csc_op20(0, |a| a.p[0] = pg_handles).p[1].cast();
                } else if sift_par_filter_claim(par) {
                    h.filter = csc_op20(0, |a| a.p[0] = pg_handles).p[1].cast();
                    sift_par_filter_publish(par, h.filter.cast());
                } else {
                    h.filter = sift_par_filter_attach(par, h.cxt).cast();
                }
                *empty_io = h.filter.is_null() || (*h.filter).nsb == 0;
            } else if op == 1 {
                let old = r3_host_mcxt_switch(h.cxt);
                let par = &*h.par_ptr;
                let mut len = 0usize;
                let sh = if !par.sh.is_null() {
                    sift_par_get_bind(par, &mut len)
                } else {
                    ptr::null()
                };
                let dir_ptr = if !sh.is_null() {
                    sift_shared_dir(sh).cast_mut()
                } else {
                    ptr::null_mut()
                };
                h.st = sift_state_open_dir(h.index, h.cxt, dir_ptr);
                h.plan = crate::bm25::pg_a::scan_init::csc_bind_queries_inner(
                    pg_handles,
                    h.st,
                    mode,
                    if mode == SIFT_MODE_RANKED {
                        sh
                    } else {
                        ptr::null()
                    },
                );
                *empty_io = h.plan.is_null();
                r3_host_mcxt_switch(old);
            } else if op == 3 && !h.plan.is_null() && h.nattr > 0 {
                let old = r3_host_mcxt_switch(h.cxt);
                if h.has_attr_param {
                    let (empty, ptr_at, n_at) =
                        crate::bm25::pg_a::scan_exec_b::cscan_eval_param_attrs_inner(pg_handles);
                    if empty {
                        *empty_io = true;
                    } else if n_at > 0 {
                        sift_plan_set_attrs(h.plan, ptr_at, n_at);
                    }
                } else {
                    sift_plan_set_attrs(h.plan, h.attr_ptr.cast(), h.nattr);
                }
                r3_host_mcxt_switch(old);
            } else if op == 4 {
                let old = r3_host_mcxt_switch(h.cxt);
                let dir_ver = crate::bm25::eval_api::sift_plan_dir_version(h.plan);
                let _ = csc_op20(3, |a| {
                    a.p[0] = pg_handles;
                    a.u[0] = u64::from(dir_ver);
                });
                h.vis_open = true;
                let vcb_typed: Option<
                    unsafe extern "C" fn(
                        *mut c_void,
                        *mut CItemPointerData,
                        bool,
                        *mut *mut c_void,
                    ) -> bool,
                > = if let Some(f) = verify_cb {
                    // Store as function pointer compatible with CScanHead::vcb via raw fn ptr trampoline
                    let _ = f;
                    None
                } else {
                    None
                };
                let _ = vcb_typed;
                // Store exact C verify_cb via C leaf op 20 sub 7 to avoid transmute!
                let _ = csc_op20(7, |a| {
                    a.p[0] = pg_handles;
                    a.p[1] = verify_cb.map_or(ptr::null_mut(), |f| f as *mut c_void);
                    a.p[2] = verify_arg;
                });
                *need_heap_out =
                    h.ncols > 0 || !h.quals.is_null() || sift_plan_recheck_needed(h.plan);
                if mode == SIFT_MODE_RANKED && nkeys == 0 {
                    if !h.filter.is_null() {
                        sift_plan_set_filter(h.plan, h.filter.cast());
                    }
                    h.rank = sift_rank_begin(h.plan, k, h.vcb, h.varg);
                    if ties {
                        sift_rank_ties(h.rank);
                    }
                    if !h.group_floor.is_null() {
                        sift_rank_group_floor(h.rank, h.group_floor);
                    }
                    if !(*h.par_ptr).sh.is_null() {
                        sift_rank_parallel(h.rank, h.par_ptr.cast());
                    }
                    if need_max {
                        *max_score_out = sift_rank_max_score(h.rank);
                    }
                } else if mode == SIFT_MODE_UNORDERED {
                    h.it = sift_iter_begin(h.plan);
                    if !(*h.par_ptr).sh.is_null() {
                        sift_iter_ranges(h.it, Some(sift_par_next_range), h.par_ptr.cast());
                    }
                }
                r3_host_mcxt_switch(old);
            } else if op == 5 {
                let ps = if !h.plan.is_null() {
                    sift_plan_stats(h.plan)
                } else {
                    ptr::null()
                };
                let (hchecks, hpages) = if h.vis_open {
                    let v = &*h.vis_ptr.cast::<crate::r3_csys_ffi::vis::CSiftVis>();
                    let r = (v.heap_checks, v.heap_pages);
                    crate::r3_csys_ffi::vis::sift_vis_end(h.vis_ptr.cast());
                    r
                } else {
                    (0, 0)
                };
                *stats_out = Bm25aScanStats {
                    has_plan: !ps.is_null(),
                    searches: if !ps.is_null() { (*ps).searches } else { 0 },
                    sb_scanned: if !ps.is_null() { (*ps).sb_scanned } else { 0 },
                    blocks_scored: if !ps.is_null() {
                        (*ps).blocks_scored
                    } else {
                        0
                    },
                    blocks_skipped: if !ps.is_null() {
                        (*ps).blocks_skipped
                    } else {
                        0
                    },
                    candidates: if !ps.is_null() { (*ps).candidates } else { 0 },
                    verified: if !ps.is_null() { (*ps).verified } else { 0 },
                    heap_checks: hchecks,
                    heap_pages: hpages,
                    has_filter: !h.filter.is_null(),
                    filter_sbs: if !h.filter.is_null() {
                        (*h.filter).nsb
                    } else {
                        0
                    },
                    filter_exact: if !h.filter.is_null() {
                        (*h.filter).exact_pages
                    } else {
                        0
                    },
                    filter_lossy: if !h.filter.is_null() {
                        (*h.filter).lossy_pages
                    } else {
                        0
                    },
                };
                if !h.rank.is_null() {
                    sift_rank_end(h.rank);
                }
                if !h.it.is_null() {
                    sift_iter_end(h.it);
                }
                if !h.st.is_null() {
                    sift_state_close(h.st);
                }
                h.rank = ptr::null_mut();
                h.it = ptr::null_mut();
                h.st = ptr::null_mut();
                h.plan = ptr::null_mut();
                h.filter = ptr::null_mut();
                h.vis_open = false;
                h.ahead_pos = 0;
                h.ahead_n = 0;
                h.ahead_blk = 0;
                h.ahead_done = false;
                r3_host_mcxt_reset(h.cxt);
                h.kcx = ptr::null_mut();
            } else if op == 6 {
                *plan_docs_out = sift_plan_docs(h.plan);
            } else if op == 7 {
                if !h.it.is_null() {
                    sift_iter_end(h.it);
                }
                h.it = ptr::null_mut();
                h.ahead_pos = 0;
                h.ahead_n = 0;
                h.ahead_blk = 0;
                h.ahead_done = false;
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cscan_dsm_op_rs(
    op: c_int,
    node: *mut c_void,
    pg_handles: *mut c_void,
    pcxt_or_toc: *mut c_void,
    coord: *mut c_void,
    mode: c_int,
    size_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs DSM estimate/init/reinit/worker setup inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let h = &mut *pg_handles.cast::<CScanHead>();
            let mut eb = SiftErrBuf::zeroed();
            if op == 0 {
                let nw = csc_op20(4, |a| {
                    a.p[0] = node;
                    a.p[1] = pg_handles;
                    a.p[2] = pcxt_or_toc;
                    a.i[1] = 0;
                })
                .i[2] as c_int;
                if !size_out.is_null() {
                    *size_out = sift_par_estimate(nw);
                }
                return;
            }
            let res = csc_op20(4, |a| {
                a.p[0] = node;
                a.p[1] = pg_handles;
                a.p[2] = pcxt_or_toc;
                a.p[3] = coord;
                a.i[1] = i64::from(op);
            });
            if op == 3 {
                return;
            }
            let nw = res.i[2] as c_int;
            let nb = res.u[0] as u32;
            let hsbs = if nb > 0 {
                (nb - 1) / (SIFT_SB_PAGES as u32) + 1
            } else {
                0
            };
            let par = &*h.par_ptr;
            if op == 2 {
                sift_par_reinit(par.sh, par.area, nw, hsbs);
            } else {
                sift_par_init(par.sh, nw, hsbs);
            }
            if mode == SIFT_MODE_RANKED {
                let (tmp, old) = crate::bm25::pg_a::ranges_exec::mcxt_enter_small(
                    c"sift parallel bind".as_ptr(),
                    &mut eb,
                );
                let ist = sift_state_open(h.index, tmp);
                let pl = crate::bm25::pg_a::scan_init::csc_bind_queries_inner(
                    pg_handles,
                    ist,
                    mode,
                    ptr::null(),
                );
                if !pl.is_null() {
                    let mut len = 0usize;
                    let d = sift_plan_export(pl, &mut len);
                    sift_par_set_bind(par.sh, par.area, d, len);
                }
                sift_state_close(ist);
                r3_host_mcxt_switch(old);
                r3_host_mcxt_delete(tmp);
            } else {
                let mut dir = ptr::null_mut();
                check_st(r3_eval_dir_read(h.index, &mut dir, &mut eb), &eb);
                let mut len = 0usize;
                let b = sift_dir_export(dir, &mut len);
                sift_par_set_bind(par.sh, par.area, b, len);
                r3_host_pfree(b);
                r3_host_pfree(dir);
                let _ = csc_op20(4, |a| a.i[1] = 9);
            }
        })
    }
}

pub(crate) unsafe fn cscan_iter_next_rs(
    pg_handles: *mut c_void,
    need_heap: bool,
    pm_out: *mut CSiftPageMatch,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs iterator and optional prefetch ring buffer inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let h = &mut *pg_handles.cast::<CScanHead>();
            if !need_heap || !h.heap_is_pg_heap {
                *ok_out = sift_iter_next(h.it, pm_out);
                return;
            }
            let pref = csc_op20(5, |a| a.i[1] = 0).b[0];
            if !pref {
                *ok_out = sift_iter_next(h.it, pm_out);
                return;
            }
            while (h.ahead_n as usize) < PREFETCH_PAGES && !h.ahead_done {
                let idx = ((h.ahead_pos + h.ahead_n) as usize) % PREFETCH_PAGES;
                let pm = &mut h.ahead[idx];
                if !sift_iter_next(h.it, pm) {
                    h.ahead_done = true;
                } else {
                    if pm.blk.wrapping_sub(h.ahead_blk) > PREFETCH_GAP {
                        let _ = csc_op20(5, |a| {
                            a.p[0] = h.heap;
                            a.i[1] = 1;
                            a.u[0] = u64::from(pm.blk);
                        });
                    }
                    h.ahead_blk = pm.blk;
                    h.ahead_n += 1;
                }
            }
            *ok_out = h.ahead_n > 0;
            if *ok_out {
                *pm_out = h.ahead[h.ahead_pos as usize];
                h.ahead_pos = ((h.ahead_pos as usize + 1) % PREFETCH_PAGES) as c_int;
                h.ahead_n -= 1;
            }
        })
    }
}

pub(crate) unsafe fn cscan_vis_filter_page_rs(
    pg_handles: *mut c_void,
    blk: u32,
    offmask: *mut u64,
    vm_sb_io: *mut u32,
    allvis: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: filters page visibility using `r3_eval_vis_*`.
    unsafe {
        let h = &*pg_handles.cast::<CScanHead>();
        let sb = blk >> SIFT_SB_SHIFT;
        let pg = (blk as usize) & (SIFT_SB_PAGES - 1);
        if sb != *vm_sb_io {
            *vm_sb_io = sb;
            let st = r3_eval_vis_sb_mask(h.vis_ptr, sb, allvis, err);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        if ((*allvis.add(pg / 64) >> (pg % 64)) & 1) == 0 {
            let mut n = 0;
            return r3_eval_vis_filter_page(h.vis_ptr, blk, offmask, &mut n, err);
        }
        SiftStatus::Ok
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cscan_rank_next_rs(
    pg_handles: *mut c_void,
    late: bool,
    nread: i64,
    nkept: i64,
    want: i64,
    blk_out: *mut u32,
    off_out: *mut u16,
    score_out: *mut f32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls `sift_rank_feedback` + `sift_rank_next` directly inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let h = &*pg_handles.cast::<CScanHead>();
            if late {
                sift_rank_feedback(h.rank, nread, nkept, want);
            }
            let mut tid = CItemPointerData::new(0, 0);
            let mut sc = 0.0f32;
            let ok = sift_rank_next(h.rank, &mut tid, &mut sc);
            *ok_out = ok;
            if ok {
                *blk_out = tid.block();
                *off_out = tid.ip_posid;
                *score_out = sc;
            }
        })
    }
}

pub(crate) unsafe fn cscan_rank_reopen_rs(pg_handles: *mut c_void) {
    // SAFETY: reopens ranker directly.
    unsafe {
        let h = &*pg_handles.cast::<CScanHead>();
        sift_rank_reopen(h.rank);
    }
}

pub(crate) unsafe fn cscan_count_rs(
    pg_handles: *mut c_void,
    empty: bool,
    grouped: bool,
    gcounts_out: *mut CSiftGroupCounts,
    scalar_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs grouped or scalar count directly in Rust inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let h = &*pg_handles.cast::<CScanHead>();
            *scalar_out = 0;
            if !empty {
                if grouped {
                    let old = r3_host_mcxt_switch(h.cxt);
                    *scalar_out = sift_eval_count_grouped(
                        h.plan,
                        h.vis_ptr,
                        h.gcol.as_ptr(),
                        h.ngcols,
                        bm25a_csc_group_verify,
                        pg_handles,
                        gcounts_out.cast(),
                    );
                    r3_host_mcxt_switch(old);
                } else {
                    let next_fn = if !(*h.par_ptr).sh.is_null() {
                        Some(
                            sift_par_next_range
                                as unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> bool,
                        )
                    } else {
                        None
                    };
                    *scalar_out = sift_eval_count_ranges(
                        h.plan,
                        h.vis_ptr,
                        h.vcb,
                        h.varg,
                        next_fn,
                        h.par_ptr.cast(),
                    );
                }
            }
        })
    }
}

pub(crate) unsafe fn cscan_epq_eval_doc_rs(
    pg_handles: *mut c_void,
    score_out: *mut f32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: fetches doc text in `tmpcx` and runs `sift_plan_eval_doc` inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let h = &*pg_handles.cast::<CScanHead>();
            let old = r3_host_mcxt_switch(h.tmpcx);
            let doc = csc_op20(6, |a| a.p[0] = pg_handles).p[1];
            let mut sc = 0.0f32;
            let ok = !doc.is_null() && sift_plan_eval_doc(h.plan, doc, &mut sc);
            *ok_out = ok;
            *score_out = sc;
            r3_host_mcxt_switch(old);
            r3_host_mcxt_reset(h.tmpcx);
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cscan_keyed_op_rs(
    op: c_int,
    pg_handles: *mut c_void,
    round_cx: *mut c_void,
    pa: *mut c_void,
    pb: *mut c_void,
    tid_io: *mut u64,
    score_io: *mut f32,
    mask: *const u64,
    held: usize,
    out_ptr: *mut *mut c_void,
    out_int: *mut c_int,
    out_bool: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: handles hitspill/filter/rank/keyed-page ops directly in Rust; delegates PG expr/sort ops to C.
    unsafe {
        if matches!(op, 0 | 1 | 14 | 15) {
            return crate::bm25::pg_a::scan_init::cscan_keyed_sub_rs(
                op, pg_handles, *tid_io, out_bool, err,
            );
        }
        if matches!(op, 5..=13 | 16 | 17) {
            return guarded_status(err, || {
                let h = &mut *pg_handles.cast::<CScanHead>();
                if op == 5 {
                    if h.ktie_in.is_null() {
                        h.ktie_in = sift_hitspill_begin(h.kcx, r3_rank_work_mem_kb() / 2, false);
                    }
                    sift_hitspill_put(h.ktie_in, *tid_io, *tid_io, 0.0);
                } else if op == 6 && !h.ktie_in.is_null() {
                    sift_hitspill_end(h.ktie_in);
                    h.ktie_in = ptr::null_mut();
                } else if op == 7 && !h.ktie_in.is_null() {
                    sift_hitspill_finish(h.ktie_in);
                } else if op == 8 {
                    let mut sc = 0.0f32;
                    *out_bool = sift_hitspill_next(h.ktie_in, tid_io, &mut sc);
                } else if op == 9 {
                    if h.kfilter.is_null() {
                        h.kfilter = sift_filter_create(h.kcx.cast());
                    }
                    sift_filter_add_page(h.kfilter, *tid_io as u32, mask);
                } else if op == 10 {
                    if !h.ktie_in.is_null() {
                        sift_hitspill_end(h.ktie_in);
                        h.ktie_in = ptr::null_mut();
                        h.kties = sift_hitspill_begin(h.kcx, r3_rank_work_mem_kb() / 2, false);
                    }
                    sift_plan_set_filter(h.plan, h.kfilter.cast());
                    h.rank = sift_rank_begin(h.plan, 0, Some(bm25a_csc_verify_kept), pg_handles);
                } else if op == 11 {
                    let mut tid = CItemPointerData::new(0, 0);
                    let mut sc = 0.0f32;
                    let ok = sift_rank_next(h.rank, &mut tid, &mut sc);
                    *out_bool = ok;
                    if ok {
                        *tid_io = (u64::from(tid.block()) << 16) | u64::from(tid.ip_posid);
                        *score_io = sc;
                    }
                } else if op == 12 {
                    sift_hitspill_put(h.kties, *tid_io, *tid_io, *score_io);
                } else if op == 13 {
                    sift_rank_end(h.rank);
                    h.rank = ptr::null_mut();
                    sift_plan_set_filter(h.plan, ptr::null_mut());
                    if !h.kties.is_null() {
                        sift_hitspill_finish(h.kties);
                    }
                } else if op == 16 {
                    let mut sc = 0.0f32;
                    let ok = !h.kties.is_null() && sift_hitspill_next(h.kties, tid_io, &mut sc);
                    *out_bool = ok;
                    *score_io = sc;
                    if !ok && !h.kties.is_null() {
                        sift_hitspill_end(h.kties);
                        h.kties = ptr::null_mut();
                    }
                } else if op == 17 && !h.kties.is_null() {
                    sift_hitspill_end(h.kties);
                    h.kties = ptr::null_mut();
                }
            });
        }
        let mut a = Bm25aCall::default();
        a.set_p(&[pg_handles, round_cx, pa, pb, mask.cast_mut().cast()]);
        a.i[0] = i64::from(op);
        a.u[0] = *tid_io;
        a.u[1] = held as u64;
        a.f[0] = f64::from(*score_io);
        let st = bm25a_leaf_fb(21, &mut a, err);
        if st == SiftStatus::Ok {
            *tid_io = a.u[0];
            *score_io = a.f[0] as f32;
            *out_ptr = a.p[5];
            *out_int = a.i[1] as c_int;
            *out_bool = a.b[0];
        }
        st
    }
}

#[inline]
pub(crate) fn cscan_keyed_row_bytes_rs(nkeys: c_int) -> usize {
    let n = nkeys.max(0) as usize;
    2 * (32 + n * 9) + 16 + 64
}

pub(crate) fn _unused_maybe_uninit_marker() {
    let _ = MaybeUninit::<u8>::uninit();
}
