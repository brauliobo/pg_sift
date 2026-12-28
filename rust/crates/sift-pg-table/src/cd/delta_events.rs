use crate::cd::api_io::CSiftColDeltaDiskReader;
use crate::cd::dir_cov_pg::{CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftColDeltaPrune};
use crate::cd::epq::{CSiftColDeltaLast, sift_epq_ack_drop_unscoped, sift_rs_epq_ack_record};
use crate::cd::fold_idx::{
    SiftRsFoldIdx, SiftRsFoldIdxGranBuildArgs, sift_rs_fold_idx_drop, sift_rs_fold_idx_gran_build,
    sift_rs_fold_idx_gran_digest, sift_rs_fold_idx_gran_state_from_gm, sift_rs_fold_idx_info,
    sift_rs_fold_idx_new, sift_rs_fold_idx_win_probe, sift_rs_fold_idx_win_set,
};
use crate::cd::foreign::CSiftColDeltaEntryHdr as ForeignEntryHdr;
use crate::cd::foreign::{
    SiftRsForeignPrepareArgs, sift_rs_foreign_begin_follow, sift_rs_foreign_finish,
    sift_rs_foreign_prepare, sift_rs_foreign_reset_active, sift_rs_foreign_scan_writers,
    sift_rs_foreign_visit_page_recs,
};
use crate::cd::mapcache::CSiftColDeltaWatch;
use crate::cd::point::CSiftColDeltaTarget;
use crate::cd::watch::{
    CSiftColDeltaWatchRead, SiftRsWatchReadRunArgs, sift_col_delta_watch_release,
    sift_rs_col_delta_watch_matches_fields, sift_rs_col_delta_watch_set, sift_rs_walk_reverse_run,
    sift_rs_watch_read_run,
};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::rs_out;
use crate::host::sift_col_delta_gran_map;
use crate::leaf::cd_exec::sift_col_delta_disk_reader;
use crate::leaf::cd_fold::cd_own as sift_pg_cd_own;
use crate::leaf::cd_fold::cd_phase_visit as sift_pg_cd_phase_visit;
use crate::leaf::cd_fold::cd_walk_rev_read_try as sift_pg_cd_walk_rev_read_try;
use crate::leaf::cd_fold::cd_walk_rev_visit_try as sift_pg_cd_walk_rev_visit_try;
use crate::leaf::cd_fold::cd_watch_read_page_try as sift_pg_cd_watch_read_page_try;
use crate::leaf::cd_fold::cd_watch_visit_try as sift_pg_cd_watch_visit_try;
use crate::leaf::cd_fold::{
    cd_corrupt_chain, cd_entry_watch_fields, cd_epq_arm_xact, cd_fold_collect_rec_try,
    cd_fold_idx_alloc_cx, cd_fold_page_read_try, cd_foreign_emit_one, cd_foreign_env,
    cd_foreign_finish_commit, cd_foreign_visit_hooks, cd_mcxt_reset, cd_mcxt_switch, cd_rel_loc,
    cd_snap_mvcc_cid, cd_xid_precedes,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result_out;
use sift_shm::RelFileLocator;
/* =========================================================================
 * 3. EPQ, Watch, Walk-Reverse, FoldIdx, Foreign direct C-ABI exports
 * ========================================================================= */
pub unsafe fn sift_epq_ack_record(
    loc: *const RelFileLocator,
    tid: u64,
    cid: u32,
    seen: &CSiftColDeltaLast,
) {
    unsafe {
        cd_epq_arm_xact();
        let _ = sift_rs_epq_ack_record(loc, tid, cid, seen);
    }
}
pub unsafe fn sift_epq_ack_on_mvcc_fetch(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    tid: u64,
) {
    let mut cid = 0u32;
    unsafe {
        if !snap.is_null() && cd_snap_mvcc_cid(snap, &mut cid) {
            let loc = cd_rel_loc(rel);
            sift_epq_ack_drop_unscoped(&loc, tid, cid);
        }
    }
}
pub unsafe fn sift_col_delta_watch_matches(
    w: *const CSiftColDeltaWatch,
    entry: *const c_void,
    a: *const CSiftColDeltaAnchor,
) -> bool {
    let (mut pid, mut mblk, mut mgen, mut tblk) = (0u64, 0u32, 0u64, 0u32);
    unsafe {
        cd_entry_watch_fields(entry.cast(), &mut pid, &mut mblk, &mut mgen, &mut tblk);
        sift_rs_col_delta_watch_matches_fields(
            w,
            mblk,
            mgen,
            tblk,
            (*a).delta_head_blkno,
            c_int::from((*a).npages),
        )
    }
}
#[derive(Debug)]
pub struct SiftColDeltaWatchReadArgs {
    pub prune: *const CSiftColDeltaPrune,
    pub visit: *mut c_void,
    pub arg: *mut c_void,
    pub r: *mut CSiftColDeltaWatchRead,
}
impl SiftColDeltaWatchReadArgs {
    #[inline(always)]
    pub fn new(
        prune: *const CSiftColDeltaPrune,
        visit: *mut c_void,
        arg: *mut c_void,
        r: *mut CSiftColDeltaWatchRead,
    ) -> Self {
        Self {
            prune,
            visit,
            arg,
            r,
        }
    }
}
pub unsafe fn sift_col_delta_watch_read(
    rel: *mut sift_abi::HostRel,
    entry: *const c_void,
    a: *const CSiftColDeltaAnchor,
    entries: *const CSiftColDeltaDirEntry,
    manifest_ver: u64,
    w: *const CSiftColDeltaWatch,
    SiftColDeltaWatchReadArgs {
        prune,
        visit,
        arg,
        r,
    }: SiftColDeltaWatchReadArgs,
) -> bool {
    let (mut pid, mut mblk, mut mgen, mut tblk) = (0u64, 0u32, 0u64, 0u32);
    unsafe {
        cd_entry_watch_fields(entry.cast(), &mut pid, &mut mblk, &mut mgen, &mut tblk);
        let mut d = CSiftColDeltaDiskReader {
            rel,
            part_id: pid as u32,
            snap_manifest_ver: manifest_ver,
            head_mask: ptr::null_mut(),
        };
        let reader = sift_col_delta_disk_reader(&mut d);
        pg_result_out(rel, false, |ok| {
            sift_rs_watch_read_run(SiftRsWatchReadRunArgs {
                manifest_blk: mblk,
                manifest_gen: mgen,
                tail_blk: tblk,
                anchor: a,
                entries,
                w,
                prune,
                reader: (&raw const reader),
                read_page_try: sift_pg_cd_watch_read_page_try,
                visit_try: sift_pg_cd_watch_visit_try,
                visit_fn: visit,
                visit_arg: arg,
                r,
                ok_out: ok,
            })
        })
    }
}
pub unsafe fn sift_col_delta_watch_set(
    w: *mut CSiftColDeltaWatch,
    a: *const CSiftColDeltaAnchor,
    r: &CSiftColDeltaWatchRead,
) {
    unsafe { sift_rs_col_delta_watch_set(w, c_int::from((*a).npages), r) };
}
pub unsafe fn sift_col_delta_walk_reverse(
    anchor: *const CSiftColDeltaAnchor,
    reader: *const CSiftColDeltaPageReader,
    visit: *mut c_void,
    arg: *mut c_void,
) -> *const c_char {
    unsafe {
        pg_global::result_out(ptr::null(), |why| {
            sift_rs_walk_reverse_run(
                &*anchor,
                reader,
                sift_pg_cd_walk_rev_read_try,
                sift_pg_cd_walk_rev_visit_try,
                visit,
                arg,
                why,
            )
        })
    }
}
pub unsafe fn sift_col_delta_fold_idx_new(
    gens: *const u64,
    ngens: c_int,
    npages: c_int,
) -> *mut SiftRsFoldIdx {
    unsafe {
        let wcx = cd_fold_idx_alloc_cx();
        let x = sift_rs_fold_idx_new(
            opt_slice(gens, ngens.max(0) as usize),
            ngens,
            npages,
            wcx.cast(),
        );
        sift_pg_cd_own(x.cast(), sift_rs_fold_idx_drop);
        x
    }
}
pub unsafe fn sift_col_delta_fold_idx_reset(x: *mut SiftRsFoldIdx) {
    if x.is_null() {
        return;
    }
    let mut wcx = ptr::null_mut();
    unsafe {
        sift_rs_fold_idx_info(
            x,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut wcx,
        );
        if !wcx.is_null() {
            cd_mcxt_reset(wcx.cast());
        }
        sift_rs_fold_idx_win_set(x, false, 0, 0, 0, false, ptr::null_mut());
    }
}
#[derive(Debug)]
pub struct SiftColDeltaFoldIdxGranArgs {
    pub x: *mut SiftRsFoldIdx,
    pub gen_id: c_int,
    pub granule_id: u32,
    pub page_fn: *mut c_void,
    pub page_ctx: *mut c_void,
    pub npages: c_int,
    pub nrecords: u32,
    pub tid_remap_only: bool,
}
unsafe fn fold_idx_build_in_wcx(
    args: SiftColDeltaFoldIdxGranArgs,
    win_hi: u32,
    row_lo: u32,
    row_hi: u32,
    cache_win: bool,
) -> *const c_void {
    let SiftColDeltaFoldIdxGranArgs {
        x,
        gen_id,
        granule_id,
        page_fn,
        page_ctx,
        npages,
        nrecords,
        tid_remap_only,
    } = args;
    unsafe {
        sift_col_delta_fold_idx_reset(x);
        let mut wcx = ptr::null_mut();
        sift_rs_fold_idx_info(
            x,
            gen_id,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut wcx,
        );
        let old = cd_mcxt_switch(wcx.cast());
        let gm = rs_out(ptr::null_mut(), ptr::null(), |out, eb| {
            sift_rs_fold_idx_gran_build(SiftRsFoldIdxGranBuildArgs {
                x,
                gen_idx: gen_id,
                granule_id,
                win_hi,
                row_lo,
                row_hi,
                cache_win,
                npages,
                nrecords,
                tid_remap_only,
                page_read_try: cd_fold_page_read_try,
                page_fn,
                page_ctx,
                collect_rec_try: cd_fold_collect_rec_try,
                gm_out: out,
                err: eb,
            })
        });
        let _ = cd_mcxt_switch(old);
        gm.cast()
    }
}
pub unsafe fn sift_col_delta_fold_idx_gran(args: SiftColDeltaFoldIdxGranArgs) -> *const c_void {
    let (mut win_hi, mut win_map) = (0u32, ptr::null_mut());
    unsafe {
        let probe = sift_rs_fold_idx_win_probe(
            args.x,
            args.gen_id,
            args.granule_id,
            args.tid_remap_only,
            &mut win_hi,
            &mut win_map,
        );
        if probe == 2 {
            return ptr::null();
        }
        if probe == 1 {
            return sift_col_delta_gran_map(win_map.cast(), args.granule_id).cast();
        }
        fold_idx_build_in_wcx(args, win_hi, 0, u32::MAX, true)
    }
}
pub unsafe fn sift_col_delta_fold_idx_gran_slice(
    args: SiftColDeltaFoldIdxGranArgs,
    row_lo: u32,
    row_hi: u32,
) -> *const c_void {
    let win_hi = args.granule_id.saturating_add(1);
    unsafe { fold_idx_build_in_wcx(args, win_hi, row_lo, row_hi, false) }
}
pub unsafe fn sift_col_delta_fold_idx_part_digest(
    x: *mut SiftRsFoldIdx,
    gen_id: c_int,
    page_fn: *mut c_void,
    page_ctx: *mut c_void,
    npages: c_int,
    nrecords: u32,
) -> u64 {
    let (mut digest, mut ngranules) = (0u64, 0u32);
    unsafe {
        sift_pg_cd_phase_visit(3);
        sift_rs_fold_idx_info(
            x,
            gen_id,
            &mut ngranules,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        for g in 0..ngranules {
            let gm = sift_col_delta_fold_idx_gran(SiftColDeltaFoldIdxGranArgs {
                x,
                gen_id,
                granule_id: g,
                page_fn,
                page_ctx,
                npages,
                nrecords,
                tid_remap_only: false,
            });
            digest = digest.wrapping_add(sift_rs_fold_idx_gran_digest(g, gm.cast()));
        }
    }
    digest
}
#[derive(Debug)]
pub struct SiftColDeltaFoldIdxGranStateArgs {
    pub x: *mut SiftRsFoldIdx,
    pub gen_id: c_int,
    pub granule_id: u32,
    pub page_fn: *mut c_void,
    pub page_ctx: *mut c_void,
    pub npages: c_int,
    pub nrecords: u32,
    pub delta_cut: *mut u64,
    pub hash_lo: *mut u64,
    pub hash_hi: *mut u64,
    pub cols_out: *mut *mut c_void,
    pub ncols_out: *mut u32,
}
pub unsafe fn sift_col_delta_fold_idx_gran_state(
    SiftColDeltaFoldIdxGranStateArgs {
        x,
        gen_id,
        granule_id,
        page_fn,
        page_ctx,
        npages,
        nrecords,
        delta_cut,
        hash_lo,
        hash_hi,
        cols_out,
        ncols_out,
    }: SiftColDeltaFoldIdxGranStateArgs,
) -> bool {
    unsafe {
        let gm = sift_col_delta_fold_idx_gran(SiftColDeltaFoldIdxGranArgs {
            x,
            gen_id,
            granule_id,
            page_fn,
            page_ctx,
            npages,
            nrecords,
            tid_remap_only: false,
        });
        sift_pg_cd_phase_visit(4);
        sift_rs_fold_idx_gran_state_from_gm(
            gm.cast(),
            delta_cut,
            hash_lo,
            hash_hi,
            cols_out.cast(),
            ncols_out,
        )
    }
}
struct ForeignVisitCtx {
    part_gen: u64,
    granule: u32,
}
unsafe extern "C" fn foreign_visit_page_cb(
    arg: *mut c_void,
    _blk: u32,
    page: *const c_char,
    from_used: u32,
) -> bool {
    unsafe {
        let vc = &*arg.cast::<ForeignVisitCtx>();
        let mut loc = RelFileLocator::default();
        let (mut primary, mut tx_xmin, mut tick) = (false, 0u32, 0u64);
        cd_foreign_env(
            ptr::null_mut(),
            &mut loc,
            &mut primary,
            &mut tx_xmin,
            &mut tick,
        );
        sift_rs_foreign_visit_page_recs(
            page,
            from_used,
            vc.part_gen,
            vc.granule,
            tx_xmin,
            cd_xid_precedes,
        );
        cd_foreign_visit_hooks(page, from_used, vc.part_gen, vc.granule);
    }
    true
}
struct ForeignWriterEmit {
    t: *const CSiftColDeltaTarget,
    ops: *const c_void,
    w: *mut c_void,
}
unsafe extern "C" fn foreign_emit_writer_cb(ctx: *mut c_void, h: *const ForeignEntryHdr) -> bool {
    unsafe {
        let e = &*ctx.cast::<ForeignWriterEmit>();
        cd_foreign_emit_one(&*e.t, e.ops.cast(), e.w.cast(), &*h)
    }
}
pub unsafe fn sift_tbl_cd_foreign_writers_into(
    rel: *mut sift_abi::HostRel,
    entry: *const c_void,
    anchor: *const CSiftColDeltaAnchor,
    t: *const CSiftColDeltaTarget,
    ops: *const c_void,
    appends: u64,
    w_out: *mut c_void,
) {
    let mut loc = RelFileLocator::default();
    let (mut primary, mut tx_xmin, mut tick, mut part_id) = (false, 0u32, 0u64, 0u64);
    let (mut mblk, mut mgen, mut tblk) = (0u32, 0u64, 0u32);
    let mut watch = crate::cd::mapcache::CSiftColDeltaWatch::default();
    let (mut need_meta, mut sorted) = (false, 0);
    unsafe {
        cd_foreign_env(rel, &mut loc, &mut primary, &mut tx_xmin, &mut tick);
        cd_entry_watch_fields(entry.cast(), &mut part_id, &mut mblk, &mut mgen, &mut tblk);
        let tr = &*t;
        sift_rs_foreign_prepare(SiftRsForeignPrepareArgs {
            loc: &loc,
            part_id,
            part_gen: tr.part_gen,
            granule: tr.granule_id,
            tx_xmin,
            primary,
            appends,
            tick,
            xid_precedes: cd_xid_precedes,
            watch_out: (&raw mut watch),
            need_follow_out: &mut need_meta,
            sorted_out: &mut sorted,
        });
        let changed = need_meta || !sift_col_delta_watch_matches(&watch, entry, anchor);
        if changed {
            let mut r = CSiftColDeltaWatchRead::default();
            let prune = CSiftColDeltaPrune {
                part_gen: tr.part_gen,
                granule_lo: tr.granule_id,
                granule_hi: tr.granule_id,
                by_granule: true,
                attnum_bloom: 0,
            };
            let mut vc = ForeignVisitCtx {
                part_gen: tr.part_gen,
                granule: tr.granule_id,
            };
            sift_rs_foreign_begin_follow();
            let read_watch = |w: &CSiftColDeltaWatch, vc: &mut ForeignVisitCtx, r: &mut _| {
                sift_col_delta_watch_read(
                    rel,
                    entry,
                    anchor,
                    ptr::null(),
                    0,
                    w,
                    SiftColDeltaWatchReadArgs::new(
                        &prune,
                        (foreign_visit_page_cb as *const ()).cast_mut().cast(),
                        (vc as *mut ForeignVisitCtx).cast(),
                        r,
                    ),
                )
            };
            if !read_watch(&watch, &mut vc, &mut r) {
                let had_watch = watch.npages > 0;
                sift_rs_foreign_reset_active((&raw mut watch));
                sorted = 0;
                if !had_watch || !read_watch(&watch, &mut vc, &mut r) {
                    cd_corrupt_chain(rel, part_id);
                }
            }
            sift_col_delta_watch_set(&mut watch, anchor, &r);
            sift_col_delta_watch_release(&mut r);
        }
        cd_foreign_finish_commit(changed, &mut tick);
        sift_rs_foreign_finish(changed, sorted, (&raw const watch), appends, primary, tick);
        let mut emit_ctx = ForeignWriterEmit { t, ops, w: w_out };
        sift_rs_foreign_scan_writers(tr.tid, foreign_emit_writer_cb, (&raw mut emit_ctx).cast());
    }
}
