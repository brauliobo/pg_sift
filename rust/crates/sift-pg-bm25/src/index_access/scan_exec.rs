pub(crate) use crate::consts::{SIFT_ATTR_MAXCOLS, SIFT_MODE_RANKED, SIFT_MODE_UNORDERED};
use crate::dispatch::eval::{eval_vis_filter_page, eval_vis_sb_mask, rank_work_mem_kb};
use crate::entry::cache_api::{HitSpill, hitspill_begin};
use crate::eval::{sift_plan_set_attrs, sift_plan_set_filter, sift_plan_stats, sift_state_close};
use crate::eval_abi::{CSiftFilter, CSiftGroupCounts, CSiftIndexState, CSiftMatchIter, CSiftPageMatch, CSiftPlan};
use crate::eval_api::{
    sift_index_dir_export, sift_iter_begin, sift_iter_next, sift_plan_docs, sift_plan_export, sift_state_open,
    sift_state_open_dir,
};
use crate::host::{alloc_typed, pg_mcxt_reset, pg_pfree, unwrap_or_raise};
use crate::index_access::host::build::Bm25aScanStats;
use crate::index_access::requests::Request;
use crate::index_access::{guarded_call, in_context, requests};
use crate::iter::{sift_iter_end, sift_iter_ranges};
use crate::parallel::{
    CSiftPar, sift_par_estimate, sift_par_get_bind, sift_par_init, sift_par_next_range, sift_par_reinit,
    sift_par_set_bind,
};
use crate::phrase_api::{sift_plan_eval_doc, sift_plan_recheck_needed};
use crate::rank_abi::RankHandle;
use crate::rank_api::{
    sift_rank_begin, sift_rank_end, sift_rank_feedback, sift_rank_group_floor, sift_rank_max_score, sift_rank_next,
    sift_rank_parallel, sift_rank_reopen, sift_rank_ties,
};
use crate::seg_abi::{CItemPointerData, SIFT_SB_PAGES, SIFT_SB_SHIFT};
use crate::seg_abi::{OffsetMask, PageMask};
use crate::views::FilterView;
use crate::wbind::scoring::sift_shared_dir;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::abi::engine::SiftFilter;
use sift_pg_base::pg::PgBox;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_core::sys::root::filter::{sift_filter_add_page, sift_filter_create};
const PREFETCH_PAGES: usize = 16;
const PREFETCH_GAP: u32 = 8;
pub(crate) type ScanSlot<'a> = Option<PgRef<'a, sift_abi::HostSlot>>;
pub(crate) struct ScanHandles(pub(super) core::ptr::NonNull<CScanHead>);
/// C-ABI prefix of `CScanPg` in `src/host_pg/bm25_pg_a_scan.h`.
#[repr(C)]
pub(crate) struct CScanHead {
    pub st: *mut CSiftIndexState,
    pub plan: *mut CSiftPlan,
    pub filter: *mut SiftFilter,
    pub kfilter: *mut SiftFilter,
    pub rank: *mut RankHandle,
    pub it: *mut CSiftMatchIter,
    pub ktie_in: *mut HitSpill,
    pub kties: *mut HitSpill,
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
    pub attr_ptr: *mut crate::seg_abi::CSiftAttrTest,
    pub vcb: Option<
        unsafe extern "C" fn(*mut c_void, *mut CItemPointerData, bool, *mut *mut sift_abi::handles::Varlena) -> bool,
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
    unsafe {
        requests::ScanAction::run_checked(|a| {
            a.action = sub;
            fill(a);
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cscan_start_op_rs(
    op: c_int,
    pg_handles: &ScanHandles,
    mode: c_int,
    k: i64,
    ties: bool,
    nkeys: c_int,
    need_max: bool,
    verify: Option<PgRef<'_, super::custom_scan::CScanState>>,
    empty_io: &mut bool,
    need_heap_out: &mut bool,
    max_score_out: &mut f32,
    plan_docs_out: &mut f64,
    stats_out: &mut Bm25aScanStats,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let h = pg_handles.0.as_ptr();
            if op == 0 {
                let par = (*(*h).par_ptr).participant();
                if let Some(par) = par.filter(|par| !par.board().filter.claim()) {
                    let filter = unwrap_or_raise(alloc_typed::<CSiftFilter>((*h).cxt.as_ref(), 1, true, false))
                        .as_mut_ptr()
                        .cast::<CSiftFilter>();
                    filter.write(unwrap_or_raise(par.filter()));
                    (*h).filter = filter.cast();
                } else {
                    (*h).filter = csc_op20(0, |a| a.scan = pg_handles.0.as_ptr().cast()).state.cast();
                    let filter = (*h).filter.cast::<CSiftFilter>();
                    if let (Some(par), Some(view)) = (par, FilterView::from_raw(filter.as_ref())) {
                        unwrap_or_raise(par.publish_filter(&*filter, &view));
                    }
                }
                *empty_io = (*h).filter.is_null() || (*(*h).filter).nsb == 0;
            } else if op == 1 {
                McxtRef::from_raw((*h).cxt).switch(|| {
                    let par = &*(*h).par_ptr;
                    let mut len = 0usize;
                    let sh = if !par.sh.is_null() { sift_par_get_bind(par, &mut len) } else { ptr::null() };
                    let dir_ptr = if !sh.is_null() { sift_shared_dir(sh).cast_mut() } else { ptr::null_mut() };
                    (*h).st = sift_state_open_dir((*h).index, (*h).cxt, dir_ptr);
                    (*h).plan = crate::index_access::scan_init::csc_bind_queries_inner(
                        pg_handles,
                        &mut *(*h).st,
                        mode,
                        sh.cast::<crate::eval_abi::CSharedBind>().as_ref().filter(|_| mode == SIFT_MODE_RANKED),
                    )
                    .map_or(ptr::null_mut(), ptr::from_mut);
                    *empty_io = (*h).plan.is_null();
                });
            } else if op == 3 && !(*h).plan.is_null() && (*h).nattr > 0 {
                McxtRef::from_raw((*h).cxt).switch(|| {
                    let tests = if (*h).has_attr_param {
                        super::scan_recheck::param_attrs(pg_handles, McxtRef::from_raw((*h).cxt))
                    } else {
                        Some(crate::guard::opt_slice((*h).attr_ptr, (*h).nattr as usize))
                    };
                    match tests {
                        Some(tests) => sift_plan_set_attrs(&mut *(*h).plan, tests),
                        None => *empty_io = true,
                    }
                });
            } else if op == 4 {
                McxtRef::from_raw((*h).cxt).switch(|| {
                    let dir_ver = crate::eval_api::sift_plan_dir_version((*h).plan);
                    let _ = csc_op20(3, |a| {
                        a.scan = pg_handles.0.as_ptr().cast();
                        a.value = u64::from(dir_ver);
                    });
                    (*h).vis_open = true;
                    let _ = csc_op20(7, |a| {
                        a.scan = pg_handles.0.as_ptr().cast();
                        a.state = if verify.is_some() {
                            (super::custom_scan::scan_verify_cb as *mut u8).cast()
                        } else {
                            ptr::null_mut()
                        };
                        a.data = verify.as_ptr().cast();
                    });
                    *need_heap_out = (*h).ncols > 0 || !(*h).quals.is_null() || sift_plan_recheck_needed((*h).plan);
                    if mode == SIFT_MODE_RANKED && nkeys == 0 {
                        if !(*h).filter.is_null() {
                            sift_plan_set_filter(&mut *((*h).plan), (*h).filter.cast::<CSiftFilter>().as_ref());
                        }
                        (*h).rank = sift_rank_begin((*h).plan, k, (*h).vcb, (*h).varg);
                        if ties {
                            sift_rank_ties(&mut *(*h).rank);
                        }
                        if !(*h).group_floor.is_null() {
                            sift_rank_group_floor(&mut *(*h).rank, &mut *(*h).group_floor);
                        }
                        if !(*(*h).par_ptr).sh.is_null() {
                            sift_rank_parallel((*h).rank, (*h).par_ptr.cast());
                        }
                        if need_max {
                            *max_score_out = sift_rank_max_score(&mut *(*h).rank);
                        }
                    } else if mode == SIFT_MODE_UNORDERED {
                        (*h).it = sift_iter_begin((*h).plan);
                        if !(*(*h).par_ptr).sh.is_null() {
                            sift_iter_ranges((*h).it, Some(sift_par_next_range), (*h).par_ptr.cast());
                        }
                    }
                });
            } else if op == 5 {
                let ps = if !(*h).plan.is_null() { Some(sift_plan_stats(&*((*h).plan))) } else { None };
                let (hchecks, hpages) = if (*h).vis_open {
                    let v = &*(*h).vis_ptr.cast::<sift_pg_base::abi::engine::CSiftVis>();
                    let r = (v.heap_checks, v.heap_pages);
                    crate::bm25::sift_vis_end((*h).vis_ptr.cast());
                    r
                } else {
                    (0, 0)
                };
                *stats_out = Bm25aScanStats {
                    has_plan: ps.is_some(),
                    searches: ps.map_or(0, |s| s.searches),
                    sb_scanned: ps.map_or(0, |s| s.sb_scanned),
                    blocks_scored: ps.map_or(0, |s| s.blocks_scored),
                    blocks_skipped: ps.map_or(0, |s| s.blocks_skipped),
                    candidates: ps.map_or(0, |s| s.candidates),
                    verified: ps.map_or(0, |s| s.verified),
                    heap_checks: hchecks,
                    heap_pages: hpages,
                    has_filter: !(*h).filter.is_null(),
                    filter_sbs: if !(*h).filter.is_null() { (*(*h).filter).nsb } else { 0 },
                    filter_exact: if !(*h).filter.is_null() { (*(*h).filter).exact_pages } else { 0 },
                    filter_lossy: if !(*h).filter.is_null() { (*(*h).filter).lossy_pages } else { 0 },
                };
                if !(*h).rank.is_null() {
                    sift_rank_end((*h).rank);
                }
                if !(*h).it.is_null() {
                    sift_iter_end((*h).it);
                }
                if !(*h).st.is_null() {
                    sift_state_close((*h).st);
                }
                (*h).rank = ptr::null_mut();
                (*h).it = ptr::null_mut();
                (*h).st = ptr::null_mut();
                (*h).plan = ptr::null_mut();
                (*h).filter = ptr::null_mut();
                (*h).vis_open = false;
                (*h).ahead_pos = 0;
                (*h).ahead_n = 0;
                (*h).ahead_blk = 0;
                (*h).ahead_done = false;
                pg_mcxt_reset((*h).cxt.as_ref());
                (*h).kcx = ptr::null_mut();
            } else if op == 6 {
                *plan_docs_out = sift_plan_docs((*h).plan);
            } else if op == 7 {
                if !(*h).it.is_null() {
                    sift_iter_end((*h).it);
                }
                (*h).it = ptr::null_mut();
                (*h).ahead_pos = 0;
                (*h).ahead_n = 0;
                (*h).ahead_blk = 0;
                (*h).ahead_done = false;
            }
        })
    }
}
pub(crate) unsafe fn cscan_dsm_op_rs(
    op: c_int,
    node: &sift_abi::PgNode,
    pg_handles: &ScanHandles,
    pcxt_or_toc: Option<PgRef<'_, sift_abi::PgNode>>,
    coord: Option<PgRef<'_, sift_abi::handles::SiftParShared>>,
    mode: c_int,
    size_out: &mut usize,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let h = pg_handles.0.as_ptr();
            if op == 0 {
                let nw = csc_op20(4, |a| {
                    a.scan = node.as_ptr().cast();
                    a.state = pg_handles.0.as_ptr().cast();
                    a.data = pcxt_or_toc.as_ptr().cast();
                    a.index = 0;
                })
                .count as c_int;
                *size_out = sift_par_estimate(nw);
                return;
            }
            let res = csc_op20(4, |a| {
                a.scan = node.as_ptr().cast();
                a.state = pg_handles.0.as_ptr().cast();
                a.data = pcxt_or_toc.as_ptr().cast();
                a.result = coord.as_ptr().cast();
                a.index = i64::from(op);
            });
            if op == 3 {
                return;
            }
            let nw = res.count as c_int;
            let nb = res.value as u32;
            let hsbs = if nb > 0 { (nb - 1) / (SIFT_SB_PAGES as u32) + 1 } else { 0 };
            let par = &*(*h).par_ptr;
            if op == 2 {
                sift_par_reinit(par.sh.cast(), par.area.cast(), nw, hsbs);
            } else {
                sift_par_init(par.sh.cast(), nw, hsbs);
            }
            if mode == SIFT_MODE_RANKED {
                crate::host::unwrap_or_raise(in_context(c"sift parallel bind", false, |tmp| {
                    let ist = sift_state_open((*h).index, tmp.as_ptr());
                    if let Some(pl) =
                        crate::index_access::scan_init::csc_bind_queries_inner(pg_handles, &mut *ist, mode, None)
                    {
                        let mut len = 0usize;
                        let d = sift_plan_export(pl, &mut len);
                        sift_par_set_bind(par.sh.cast(), par.area.cast(), d.cast(), len);
                    }
                    sift_state_close(ist);
                    Ok(())
                }));
            } else {
                let data = unwrap_or_raise(sift_index_dir_export(&*(*h).index, &*crate::host::pg_mcxt_current()));
                sift_par_set_bind(par.sh.cast(), par.area.cast(), data.as_ptr().cast(), data.len());
                pg_pfree(data.as_mut_ptr());
                let _ = csc_op20(4, |a| a.index = 9);
            }
        })
    }
}
pub(crate) unsafe fn cscan_iter_next_rs(
    pg_handles: &ScanHandles,
    need_heap: bool,
    pm_out: &mut CSiftPageMatch,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let h = pg_handles.0.as_ptr();
            if !need_heap || !(*h).heap_is_pg_heap {
                *ok_out = sift_iter_next((*h).it, pm_out);
                return;
            }
            let pref = csc_op20(5, |a| a.index = 0).is_null;
            if !pref {
                *ok_out = sift_iter_next((*h).it, pm_out);
                return;
            }
            while ((*h).ahead_n as usize) < PREFETCH_PAGES && !(*h).ahead_done {
                let idx = (((*h).ahead_pos + (*h).ahead_n) as usize) % PREFETCH_PAGES;
                let pm = &mut (*h).ahead[idx];
                if !sift_iter_next((*h).it, pm) {
                    (*h).ahead_done = true;
                } else {
                    if pm.blk.wrapping_sub((*h).ahead_blk) > PREFETCH_GAP {
                        let _ = csc_op20(5, |a| {
                            a.scan = (*h).heap.cast();
                            a.index = 1;
                            a.value = u64::from(pm.blk);
                        });
                    }
                    (*h).ahead_blk = pm.blk;
                    (*h).ahead_n += 1;
                }
            }
            *ok_out = (*h).ahead_n > 0;
            if *ok_out {
                *pm_out = (*h).ahead[(*h).ahead_pos as usize];
                (*h).ahead_pos = (((*h).ahead_pos as usize + 1) % PREFETCH_PAGES) as c_int;
                (*h).ahead_n -= 1;
            }
        })
    }
}
pub(crate) unsafe fn cscan_vis_filter_page_rs(
    pg_handles: &ScanHandles,
    blk: u32,
    offmask: &mut OffsetMask,
    vm_sb_io: &mut u32,
    allvis: &mut PageMask,
) -> Result<(), SiftError> {
    unsafe {
        let h = pg_handles.0.as_ptr();
        let sb = blk >> SIFT_SB_SHIFT;
        let pg = (blk as usize) & (SIFT_SB_PAGES - 1);
        if sb != *vm_sb_io {
            *vm_sb_io = sb;
            eval_vis_sb_mask(&mut *(*h).vis_ptr.cast(), sb, allvis)?;
        }
        if ((allvis[pg / 64] >> (pg % 64)) & 1) == 0 {
            eval_vis_filter_page(&mut *(*h).vis_ptr.cast(), blk, offmask)?;
        }
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cscan_rank_next_rs(
    pg_handles: &ScanHandles,
    late: bool,
    nread: i64,
    nkept: i64,
    want: i64,
    blk_out: &mut u32,
    off_out: &mut u16,
    score_out: &mut f32,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let h = pg_handles.0.as_ptr();
            if late {
                sift_rank_feedback(&mut *(*h).rank, nread, nkept, want);
            }
            let mut tid = CItemPointerData::new(0, 0);
            let mut sc = 0.0f32;
            let ok = sift_rank_next((*h).rank, &mut tid, &mut sc);
            *ok_out = ok;
            if ok {
                *blk_out = tid.block();
                *off_out = tid.ip_posid;
                *score_out = sc;
            }
        })
    }
}
pub(crate) unsafe fn cscan_rank_reopen_rs(pg_handles: &ScanHandles) {
    unsafe {
        let h = pg_handles.0.as_ptr();
        sift_rank_reopen(&mut *(*h).rank);
    }
}
pub(crate) unsafe fn cscan_count_rs(
    pg_handles: &ScanHandles,
    empty: bool,
    grouped: bool,
    gcounts_out: &mut CSiftGroupCounts,
    scalar_out: &mut i64,
) -> Result<(), SiftError> {
    unsafe {
        *scalar_out = guarded_call(|| {
            let h = pg_handles.0.as_ptr();
            if empty {
                return Ok(0);
            }
            if grouped {
                return McxtRef::from_raw((*h).cxt).switch(|| {
                    crate::count::count_grouped(
                        &mut *(*h).plan,
                        &mut *(*h).vis_ptr.cast(),
                        &(&(*h).gcol)[..(*h).ngcols as usize],
                        &mut |tid, needs_doc, keys, nulls| {
                            let mut doc = ptr::null_mut();
                            let found = crate::dispatch::host_try(|| {
                                bm25a_csc_group_verify(h.cast(), tid, needs_doc, &mut doc, keys.as_mut_ptr(), nulls)
                            })?;
                            Ok(found && (!needs_doc || crate::phrase_api::doc_pass(&*(*h).plan, &*doc, None)))
                        },
                        gcounts_out,
                    )
                });
            }
            let next = if (*(*h).par_ptr).sh.is_null() {
                None
            } else {
                Some(sift_par_next_range as unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> bool)
            };
            crate::count::count_ranges(
                &mut *(*h).plan,
                &mut *(*h).vis_ptr.cast(),
                crate::count::Verifier { callback: (*h).vcb, arg: (*h).varg },
                next,
                &*(*h).par_ptr,
            )
        })??;
        Ok(())
    }
}
pub(crate) unsafe fn cscan_epq_eval_doc_rs(
    pg_handles: &ScanHandles,
    score_out: &mut f32,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let h = pg_handles.0.as_ptr();
            let (ok, sc) = McxtRef::from_raw((*h).tmpcx).switch(|| {
                let doc = csc_op20(6, |a| a.scan = pg_handles.0.as_ptr().cast()).state;
                let mut sc = 0.0f32;
                let ok = !doc.is_null() && sift_plan_eval_doc(&*((*h).plan), &*doc.cast(), &mut sc);
                (ok, sc)
            });
            *ok_out = ok;
            *score_out = sc;
            pg_mcxt_reset((*h).tmpcx.as_ref());
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cscan_keyed_op_rs(
    op: c_int,
    pg_handles: &ScanHandles,
    round_cx: Option<&HostMemCtx>,
    pa: Option<super::keyed_scan::KeyedRow>,
    pb: Option<super::keyed_scan::KeyedRow>,
    tid_io: &mut u64,
    score_io: &mut f32,
    mask: Option<&OffsetMask>,
    held: usize,
    out_ptr: &mut Option<super::keyed_scan::KeyedRow>,
    out_int: &mut c_int,
    out_bool: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        if matches!(op, 0 | 1 | 14 | 15) {
            return crate::index_access::scan_init::cscan_keyed_sub_rs(op, pg_handles, *tid_io, out_bool);
        }
        if matches!(op, 5..=13 | 16 | 17) {
            return crate::host::guarded(|| {
                let h = pg_handles.0.as_ptr();
                if op == 5 {
                    if (*h).ktie_in.is_null() {
                        let cx = &*(*h).kcx;
                        (*h).ktie_in = cx.boxed(hitspill_begin(cx, rank_work_mem_kb() / 2, false)?)?.into_raw();
                    }
                    (*(*h).ktie_in).put(*tid_io, *tid_io, 0.0)?;
                } else if op == 6 {
                    drop(PgBox::from_raw(core::mem::replace(&mut (*h).ktie_in, ptr::null_mut())));
                } else if op == 7 {
                    if let Some(input) = (*h).ktie_in.as_mut() {
                        input.finish()?;
                    }
                } else if op == 8 {
                    let hit = (*(*h).ktie_in).next()?;
                    *out_bool = hit.is_some();
                    if let Some(hit) = hit {
                        *tid_io = hit.root;
                    }
                } else if op == 9 {
                    if (*h).kfilter.is_null() {
                        (*h).kfilter = sift_filter_create((*h).kcx);
                    }
                    sift_filter_add_page((*h).kfilter, *tid_io as u32, mask.map_or(ptr::null(), |m| m.as_ptr()));
                } else if op == 10 {
                    if !(*h).ktie_in.is_null() {
                        drop(PgBox::from_raw(core::mem::replace(&mut (*h).ktie_in, ptr::null_mut())));
                        let cx = &*(*h).kcx;
                        (*h).kties = cx.boxed(hitspill_begin(cx, rank_work_mem_kb() / 2, false)?)?.into_raw();
                    }
                    sift_plan_set_filter(&mut *((*h).plan), (*h).kfilter.cast::<CSiftFilter>().as_ref());
                    (*h).rank =
                        sift_rank_begin((*h).plan, 0, Some(bm25a_csc_verify_kept), pg_handles.0.as_ptr().cast());
                } else if op == 11 {
                    let mut tid = CItemPointerData::new(0, 0);
                    let mut sc = 0.0f32;
                    let ok = sift_rank_next((*h).rank, &mut tid, &mut sc);
                    *out_bool = ok;
                    if ok {
                        *tid_io = (u64::from(tid.block()) << 16) | u64::from(tid.ip_posid);
                        *score_io = sc;
                    }
                } else if op == 12 {
                    (*(*h).kties).put(*tid_io, *tid_io, *score_io)?;
                } else if op == 13 {
                    sift_rank_end((*h).rank);
                    (*h).rank = ptr::null_mut();
                    sift_plan_set_filter(&mut *((*h).plan), None);
                    if let Some(ties) = (*h).kties.as_mut() {
                        ties.finish()?;
                    }
                } else if op == 16 {
                    let hit = (*h).kties.as_mut().map(HitSpill::next).transpose()?.flatten();
                    *out_bool = hit.is_some();
                    if let Some(hit) = hit {
                        *tid_io = hit.root;
                        *score_io = hit.score;
                    } else {
                        *score_io = 0.0;
                        drop(PgBox::from_raw(core::mem::replace(&mut (*h).kties, ptr::null_mut())));
                    }
                } else if op == 17 {
                    drop(PgBox::from_raw(core::mem::replace(&mut (*h).kties, ptr::null_mut())));
                }
                Ok(())
            });
        }
        let [key, data] = [pa, pb].map(|row| row.map_or(ptr::null_mut(), |row| row.0.as_ptr()));
        let mut a = requests::KeyAction {
            scan: pg_handles.0.as_ptr().cast(),
            slot: round_cx.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
            key: key.cast(),
            data: data.cast(),
            output: mask.map_or(ptr::null_mut(), |m| (m.as_ptr()).cast_mut().cast()),
            ..Default::default()
        };
        a.action = i64::from(op);
        a.value = *tid_io;
        a.size = held as u64;
        a.score = f64::from(*score_io);
        let a = a.invoke()?;
        *tid_io = a.value;
        *score_io = a.score as f32;
        *out_ptr = core::ptr::NonNull::new(a.context.cast()).map(super::keyed_scan::KeyedRow);
        *out_int = a.index as c_int;
        *out_bool = a.flag;
        Ok(())
    }
}
#[inline]
pub(crate) fn cscan_keyed_row_bytes_rs(nkeys: c_int) -> usize {
    let n = nkeys.max(0) as usize;
    2 * (32 + n * 9) + 16 + 64
}
