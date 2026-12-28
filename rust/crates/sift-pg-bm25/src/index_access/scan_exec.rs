pub(crate) use crate::consts::{SIFT_ATTR_MAXCOLS, SIFT_MODE_RANKED, SIFT_MODE_UNORDERED};
use crate::dispatch::eval::{
    eval_dir_read, eval_vis_filter_page, eval_vis_sb_mask, rank_work_mem_kb,
};
use crate::entry::cache_api::{
    CSiftHitSpill, sift_hitspill_begin, sift_hitspill_end, sift_hitspill_finish,
    sift_hitspill_next, sift_hitspill_put,
};
use crate::eval::{sift_plan_set_attrs, sift_plan_set_filter, sift_plan_stats, sift_state_close};
use crate::eval_abi::{
    CSiftGroupCounts, CSiftIndexState, CSiftMatchIter, CSiftPageMatch, CSiftPlan,
};
use crate::eval_api::{
    sift_dir_export, sift_eval_count_grouped, sift_eval_count_ranges, sift_iter_begin,
    sift_iter_next, sift_plan_docs, sift_plan_export, sift_state_open, sift_state_open_dir,
};
use crate::host::{pg_mcxt_delete, pg_mcxt_reset, pg_mcxt_switch, pg_pfree};
use crate::index_access::guarded_status;
use crate::index_access::host::build::Bm25aScanStats;
use crate::index_access::ranges_exec::check_st;
use crate::index_access::requests::Request;
use crate::index_access::{guarded_call, requests};
use crate::iter::{sift_iter_end, sift_iter_ranges};
use crate::par_api::{
    CSiftPar, sift_par_estimate, sift_par_filter_attach, sift_par_filter_claim,
    sift_par_filter_publish, sift_par_get_bind, sift_par_init, sift_par_next_range,
    sift_par_reinit, sift_par_set_bind,
};
use crate::phrase_api::{sift_plan_eval_doc, sift_plan_recheck_needed};
use crate::rank_api::{
    RankHandle, sift_rank_begin, sift_rank_end, sift_rank_feedback, sift_rank_group_floor,
    sift_rank_max_score, sift_rank_next, sift_rank_parallel, sift_rank_reopen, sift_rank_ties,
};
use crate::seg_abi::{CItemPointerData, SIFT_SB_PAGES, SIFT_SB_SHIFT};
use crate::wbind::scoring::sift_shared_dir;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::engine::SiftFilter;
use sift_pg_core::sys::root::filter::{sift_filter_add_page, sift_filter_create};
const PREFETCH_PAGES: usize = 16;
const PREFETCH_GAP: u32 = 8;
/// C-ABI prefix of `CScanPg` in `src/host_pg/bm25_pg_a_scan.h`.
#[repr(C)]
pub(crate) struct CScanHead {
    pub st: *mut CSiftIndexState,
    pub plan: *mut CSiftPlan,
    pub filter: *mut SiftFilter,
    pub kfilter: *mut SiftFilter,
    pub rank: *mut RankHandle,
    pub it: *mut CSiftMatchIter,
    pub ktie_in: *mut CSiftHitSpill,
    pub kties: *mut CSiftHitSpill,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub heapslot: *mut sift_abi::HostSlot,
    pub kcache_rs: *mut c_void,
    pub cxt: *mut HostMemCtx,
    pub tmpcx: *mut HostMemCtx,
    pub kcx: *mut HostMemCtx,
    pub group_floor: *mut f32,
    pub vis_ptr: *mut c_void,
    pub par_ptr: *mut CSiftPar,
    pub bitmap: *mut c_void,
    pub quals: *mut sift_abi::PgList,
    pub attr_ptr: *mut c_void,
    pub vcb: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut CItemPointerData,
            bool,
            *mut *mut sift_abi::handles::Varlena,
        ) -> bool,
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
        doc: *mut *mut sift_abi::handles::Varlena,
    ) -> bool;
    fn bm25a_csc_group_verify(
        arg: *mut c_void,
        tid: *mut CItemPointerData,
        wd: bool,
        doc: *mut *mut sift_abi::handles::Varlena,
        ks: *mut i64,
        nm: *mut u8,
    ) -> bool;
}
#[inline]
fn csc_op20(sub: i64, fill: impl FnOnce(&mut requests::ScanAction)) -> requests::ScanAction {
    let mut a = requests::ScanAction {
        action: sub,
        ..Default::default()
    };
    fill(&mut a);
    let mut eb = SiftErrBuf::default();
    let st = unsafe { a.call(&mut eb) };
    check_st(st, &eb);
    a
}
pub(crate) struct CscanStartOpRsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) op: c_int,
    pub(crate) pg_handles: *mut CScanHead,
    pub(crate) mode: c_int,
    pub(crate) k: i64,
    pub(crate) ties: bool,
    pub(crate) nkeys: c_int,
    pub(crate) need_max: bool,
    pub(crate) verify_cb:
        Option<unsafe extern "C" fn(*mut c_void, *const c_void, bool, *mut *mut c_void) -> bool>,
    pub(crate) verify_arg: *mut c_void,
    pub(crate) empty_io: &'a0 mut bool,
    pub(crate) need_heap_out: &'a1 mut bool,
    pub(crate) max_score_out: &'a2 mut f32,
    pub(crate) plan_docs_out: &'a3 mut f64,
    pub(crate) stats_out: &'a4 mut Bm25aScanStats,
    pub(crate) err: &'a5 mut SiftErrBuf,
}
pub(crate) unsafe fn cscan_start_op_rs(
    CscanStartOpRsArgs {
        op,
        pg_handles,
        mode,
        k,
        ties,
        nkeys,
        need_max,
        verify_cb,
        verify_arg,
        empty_io,
        need_heap_out,
        max_score_out,
        plan_docs_out,
        stats_out,
        err,
    }: CscanStartOpRsArgs<'_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let h = &mut *pg_handles;
            if op == 0 {
                let par = &mut *h.par_ptr;
                if par.sh.is_null() {
                    h.filter = csc_op20(0, |a| a.scan = pg_handles.cast()).state.cast();
                } else if sift_par_filter_claim(par) {
                    h.filter = csc_op20(0, |a| a.scan = pg_handles.cast()).state.cast();
                    sift_par_filter_publish(par, h.filter.cast());
                } else {
                    h.filter = sift_par_filter_attach(par, h.cxt).cast();
                }
                *empty_io = h.filter.is_null() || (*h.filter).nsb == 0;
            } else if op == 1 {
                let old = pg_mcxt_switch(h.cxt);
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
                h.plan = crate::index_access::scan_init::csc_bind_queries_inner(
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
                pg_mcxt_switch(old);
            } else if op == 3 && !h.plan.is_null() && h.nattr > 0 {
                let old = pg_mcxt_switch(h.cxt);
                if h.has_attr_param {
                    let (empty, ptr_at, n_at) =
                        crate::index_access::scan_recheck::cscan_eval_param_attrs_inner(
                            pg_handles.cast(),
                        );
                    if empty {
                        *empty_io = true;
                    } else if n_at > 0 {
                        sift_plan_set_attrs(h.plan, ptr_at, n_at);
                    }
                } else {
                    sift_plan_set_attrs(h.plan, h.attr_ptr.cast(), h.nattr);
                }
                pg_mcxt_switch(old);
            } else if op == 4 {
                let old = pg_mcxt_switch(h.cxt);
                let dir_ver = crate::eval_api::sift_plan_dir_version(h.plan);
                let _ = csc_op20(3, |a| {
                    a.scan = pg_handles.cast();
                    a.value = u64::from(dir_ver);
                });
                h.vis_open = true;
                let vcb_typed: Option<
                    unsafe extern "C" fn(
                        *mut c_void,
                        *mut CItemPointerData,
                        bool,
                        *mut *mut sift_abi::handles::Varlena,
                    ) -> bool,
                > = if let Some(f) = verify_cb {
                    let _ = f;
                    None
                } else {
                    None
                };
                let _ = vcb_typed;
                let _ = csc_op20(7, |a| {
                    a.scan = pg_handles.cast();
                    a.state = verify_cb.map_or(ptr::null_mut(), |f| (f as *mut u8).cast());
                    a.data = verify_arg.cast();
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
                        sift_rank_group_floor(&*h.rank, h.group_floor);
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
                pg_mcxt_switch(old);
            } else if op == 5 {
                let ps = if !h.plan.is_null() {
                    sift_plan_stats(h.plan)
                } else {
                    ptr::null()
                };
                let (hchecks, hpages) = if h.vis_open {
                    let v = &*h.vis_ptr.cast::<sift_pg_base::abi::engine::CSiftVis>();
                    let r = (v.heap_checks, v.heap_pages);
                    crate::bm25::sift_vis_end(h.vis_ptr.cast());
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
                pg_mcxt_reset(h.cxt);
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
pub(crate) unsafe fn cscan_dsm_op_rs(
    op: c_int,
    node: *mut sift_abi::PgNode,
    pg_handles: *mut CScanHead,
    pcxt_or_toc: *mut c_void,
    coord: *mut c_void,
    mode: c_int,
    size_out: &mut usize,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let h = &mut *pg_handles;
            let mut eb = SiftErrBuf::default();
            if op == 0 {
                let nw = csc_op20(4, |a| {
                    a.scan = node.cast();
                    a.state = pg_handles.cast();
                    a.data = pcxt_or_toc.cast();
                    a.index = 0;
                })
                .count as c_int;
                *size_out = sift_par_estimate(nw);
                return;
            }
            let res = csc_op20(4, |a| {
                a.scan = node.cast();
                a.state = pg_handles.cast();
                a.data = pcxt_or_toc.cast();
                a.result = coord.cast();
                a.index = i64::from(op);
            });
            if op == 3 {
                return;
            }
            let nw = res.count as c_int;
            let nb = res.value as u32;
            let hsbs = if nb > 0 {
                (nb - 1) / (SIFT_SB_PAGES as u32) + 1
            } else {
                0
            };
            let par = &*h.par_ptr;
            if op == 2 {
                sift_par_reinit(par.sh.cast(), par.area.cast(), nw, hsbs);
            } else {
                sift_par_init(par.sh.cast(), nw, hsbs);
            }
            if mode == SIFT_MODE_RANKED {
                let (tmp, old) = crate::index_access::ranges_exec::mcxt_enter_small(
                    c"sift parallel bind".as_ptr(),
                    &mut eb,
                );
                let ist = sift_state_open(h.index, tmp.cast());
                let pl = crate::index_access::scan_init::csc_bind_queries_inner(
                    pg_handles,
                    ist,
                    mode,
                    ptr::null(),
                );
                if !pl.is_null() {
                    let mut len = 0usize;
                    let d = sift_plan_export(pl, &mut len);
                    sift_par_set_bind(par.sh.cast(), par.area.cast(), d.cast(), len);
                }
                sift_state_close(ist);
                pg_mcxt_switch(old.cast());
                pg_mcxt_delete(tmp.cast());
            } else {
                let mut dir = ptr::null_mut();
                check_st(eval_dir_read(h.index, &mut dir, &mut eb), &eb);
                let mut len = 0usize;
                let b = sift_dir_export(dir, &mut len);
                sift_par_set_bind(par.sh.cast(), par.area.cast(), b.cast(), len);
                pg_pfree(b);
                pg_pfree(dir);
                let _ = csc_op20(4, |a| a.index = 9);
            }
        })
    }
}
pub(crate) unsafe fn cscan_iter_next_rs(
    pg_handles: *mut CScanHead,
    need_heap: bool,
    pm_out: &mut CSiftPageMatch,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let h = &mut *pg_handles;
            if !need_heap || !h.heap_is_pg_heap {
                *ok_out = sift_iter_next(h.it, pm_out);
                return;
            }
            let pref = csc_op20(5, |a| a.index = 0).is_null;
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
                            a.scan = h.heap.cast();
                            a.index = 1;
                            a.value = u64::from(pm.blk);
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
    pg_handles: *mut CScanHead,
    blk: u32,
    offmask: *mut u64,
    vm_sb_io: &mut u32,
    allvis: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let h = &*pg_handles;
        let sb = blk >> SIFT_SB_SHIFT;
        let pg = (blk as usize) & (SIFT_SB_PAGES - 1);
        if sb != *vm_sb_io {
            *vm_sb_io = sb;
            crate::try_status!(eval_vis_sb_mask(h.vis_ptr, sb, allvis, err));
        }
        if ((*allvis.add(pg / 64) >> (pg % 64)) & 1) == 0 {
            let mut n = 0;
            return eval_vis_filter_page(h.vis_ptr, blk, offmask, &mut n, err);
        }
        SiftStatus::Ok
    }
}
pub(crate) struct CscanRankNextRsArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) pg_handles: *mut CScanHead,
    pub(crate) late: bool,
    pub(crate) nread: i64,
    pub(crate) nkept: i64,
    pub(crate) want: i64,
    pub(crate) blk_out: &'a0 mut u32,
    pub(crate) off_out: &'a1 mut u16,
    pub(crate) score_out: &'a2 mut f32,
    pub(crate) ok_out: &'a3 mut bool,
}
pub(crate) unsafe fn cscan_rank_next_rs(
    CscanRankNextRsArgs {
        pg_handles,
        late,
        nread,
        nkept,
        want,
        blk_out,
        off_out,
        score_out,
        ok_out,
    }: CscanRankNextRsArgs<'_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let h = &*pg_handles;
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
pub(crate) unsafe fn cscan_rank_reopen_rs(pg_handles: *mut CScanHead) {
    unsafe {
        let h = &*pg_handles.cast::<CScanHead>();
        sift_rank_reopen(&*h.rank);
    }
}
pub(crate) unsafe fn cscan_count_rs(
    pg_handles: *mut CScanHead,
    empty: bool,
    grouped: bool,
    gcounts_out: *mut CSiftGroupCounts,
    scalar_out: &mut i64,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let h = &*pg_handles;
            *scalar_out = 0;
            if !empty {
                if grouped {
                    let old = pg_mcxt_switch(h.cxt);
                    *scalar_out = sift_eval_count_grouped(
                        h.plan,
                        h.vis_ptr,
                        h.gcol.as_ptr(),
                        h.ngcols,
                        bm25a_csc_group_verify,
                        pg_handles.cast(),
                        gcounts_out.cast(),
                    );
                    pg_mcxt_switch(old);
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
    pg_handles: *mut CScanHead,
    score_out: &mut f32,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let h = &*pg_handles;
            let old = pg_mcxt_switch(h.tmpcx);
            let doc = csc_op20(6, |a| a.scan = pg_handles.cast()).state;
            let mut sc = 0.0f32;
            let ok = !doc.is_null() && sift_plan_eval_doc(h.plan, doc.cast(), &mut sc);
            *ok_out = ok;
            *score_out = sc;
            pg_mcxt_switch(old);
            pg_mcxt_reset(h.tmpcx);
        })
    }
}
pub(crate) struct CscanKeyedOpRsArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) op: c_int,
    pub(crate) pg_handles: *mut CScanHead,
    pub(crate) round_cx: *mut HostMemCtx,
    pub(crate) pa: *mut c_void,
    pub(crate) pb: *mut c_void,
    pub(crate) tid_io: *mut u64,
    pub(crate) score_io: *mut f32,
    pub(crate) mask: *const u64,
    pub(crate) held: usize,
    pub(crate) out_ptr: &'a0 mut *mut c_void,
    pub(crate) out_int: &'a1 mut c_int,
    pub(crate) out_bool: &'a2 mut bool,
    pub(crate) err: &'a3 mut SiftErrBuf,
}
pub(crate) unsafe fn cscan_keyed_op_rs(
    CscanKeyedOpRsArgs {
        op,
        pg_handles,
        round_cx,
        pa,
        pb,
        tid_io,
        score_io,
        mask,
        held,
        out_ptr,
        out_int,
        out_bool,
        err,
    }: CscanKeyedOpRsArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        if matches!(op, 0 | 1 | 14 | 15) {
            return crate::index_access::scan_init::cscan_keyed_sub_rs(
                op,
                pg_handles.cast(),
                *tid_io,
                out_bool,
                err,
            );
        }
        if matches!(op, 5..=13 | 16 | 17) {
            return guarded_status(err, || {
                let h = &mut *pg_handles;
                if op == 5 {
                    if h.ktie_in.is_null() {
                        h.ktie_in = sift_hitspill_begin(h.kcx, rank_work_mem_kb() / 2, false);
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
                        h.kfilter = sift_filter_create(h.kcx);
                    }
                    sift_filter_add_page(h.kfilter, *tid_io as u32, mask);
                } else if op == 10 {
                    if !h.ktie_in.is_null() {
                        sift_hitspill_end(h.ktie_in);
                        h.ktie_in = ptr::null_mut();
                        h.kties = sift_hitspill_begin(h.kcx, rank_work_mem_kb() / 2, false);
                    }
                    sift_plan_set_filter(h.plan, h.kfilter.cast());
                    h.rank =
                        sift_rank_begin(h.plan, 0, Some(bm25a_csc_verify_kept), pg_handles.cast());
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
        let mut a = requests::KeyAction {
            scan: pg_handles.cast(),
            slot: round_cx.cast(),
            key: pa.cast(),
            data: pb.cast(),
            output: mask.cast_mut().cast(),
            ..Default::default()
        };
        a.action = i64::from(op);
        a.value = *tid_io;
        a.size = held as u64;
        a.score = f64::from(*score_io);
        let st = a.call(err);
        if st == SiftStatus::Ok {
            *tid_io = a.value;
            *score_io = a.score as f32;
            *out_ptr = a.context.cast();
            *out_int = a.index as c_int;
            *out_bool = a.flag;
        }
        st
    }
}
#[inline]
pub(crate) fn cscan_keyed_row_bytes_rs(nkeys: c_int) -> usize {
    let n = nkeys.max(0) as usize;
    2 * (32 + n * 9) + 16 + 64
}
