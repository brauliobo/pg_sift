use crate::cd::api::{sift_col_delta_compact_stream, sift_col_delta_sorted_gens};
use crate::cd::api_io::sift_tbl_cd_fresh_entry_into;
use crate::cd::bridge::sift_rs_all_gens_present_sorted;
use crate::cd::compact::{
    CSiftColDeltaBatch, CSiftColDeltaCompactPlan, CSiftColDeltaHorizon, CSiftColDeltaPageSource,
    sift_col_delta_carry_begin, sift_col_delta_compact_plan_free, sift_rs_col_delta_carry_end,
    sift_rs_col_delta_carry_feed,
};
use crate::cd::delta_events::sift_col_delta_fold_idx_reset;
use crate::cd::dir_cov_pg::{CSiftExtent, sift_cddir_page_span};
use crate::cd::fold::{CFoldDensity, CSiftColDeltaGc};
use crate::cd::fold_engine::{CGcOpArg, CPartDensityIn, sift_rs_cdfo_fold_gens_collect, sift_rs_cdfo_gc_run};
use crate::cd::fold_orch::{
    FoldState, Trail, dummy_hz, fo_carry_plan, sift_pg_cd_corrupt_why, sift_pg_cd_entry_part_id,
    sift_pg_cd_fill_density_in, sift_pg_cd_fo_commit_edit, sift_pg_cd_fo_hz_reinit, sift_pg_cd_fo_prepare_check,
    sift_pg_cd_fold_due, sift_pg_cd_gc_commit_empty, sift_pg_cd_gc_replace_segment, sift_pg_cd_hc_new_on_stack,
    sift_pg_cd_holdoff, sift_pg_cd_manifest_read_cd, sift_pg_cd_manifest_read_parts, sift_pg_cd_read_next_fxid,
    sift_pg_cd_rel_is_index, sift_pg_cd_xlog_pages_written, sift_tbl_cd_fo_finish, trail_free, trail_open,
    trail_open_anchor, trail_page_cb, trail_read_blk_cb,
};
#[cfg(feature = "testing")]
use crate::cd::fold_orch::{sift_pg_cd_test_classify_bytes, trail_page_at_cb};
use crate::cd::orch::{sift_col_delta_chain_out_begin, sift_col_delta_chain_out_seal};
use crate::cd::trail::{
    sift_rs_trail_copy_dir_blks, sift_rs_trail_dir_blk_at, sift_rs_trail_extents, sift_rs_trail_info,
    sift_rs_trail_page_meta, sift_rs_trail_read_page, sift_rs_trail_set_from,
};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::init_page_recs;
use crate::host::{sift_col_delta_recs_next, sift_f2d_read_next_fxid};
use crate::leaf::lock::xid_fxid_at;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::xid::fxid_older;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_l0::wire::xid_is_valid;
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_pg_base::c::sift_host_free;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{LockMode, PartLock};
use sift_pg_core::sys::common::CFullTransactionId;
/* ---- GC, min_xid, fold_gens_collect, test_delta_maintenance ---- */
struct GcHostCtx {
    rel: *mut HostRel,
    pid: u64,
    ofx: u64,
    klo: *const u8,
    e: [u8; 256],
    t: Trail,
    src: CSiftColDeltaPageSource,
    plan: CSiftColDeltaCompactPlan,
    parts: *mut c_void,
    live: *mut u64,
    np: c_int,
    hc: *mut c_void,
    hz: CSiftColDeltaHorizon,
    shrink_prefix: CSiftColDeltaAnchor,
}
unsafe extern "C" fn count_page_cb(ctx: *mut c_void, page: *mut CSiftColDeltaBatch) {
    unsafe {
        *ctx.cast::<c_int>() += 1;
        crate::host::sift_col_delta_batch_free(page);
    }
}
unsafe fn gc_op_cb(ctx: *mut c_void, op: c_int, a: *mut CGcOpArg, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        if op == 12 {
            (*a).u64_a = sift_pg_cd_xlog_pages_written();
            return SiftStatus::Ok;
        }
        {
            let _f = || {
                let g = &mut *ctx.cast::<GcHostCtx>();
                let arg = &mut *a;
                if op == 1 {
                    arg.flag = PartLock::Compact.of(&*g.rel, g.pid).try_acquire(LockMode::EXCLUSIVE)?;
                } else if op == 2 {
                    PartLock::Change.of(&*g.rel, g.pid).acquire(LockMode::EXCLUSIVE)?;
                } else if op == 3 {
                    PartLock::Change.of(&*g.rel, g.pid).release(LockMode::EXCLUSIVE);
                    PartLock::Compact.of(&*g.rel, g.pid).release(LockMode::EXCLUSIVE);
                } else if op == 4 {
                    sift_tbl_cd_fresh_entry_into(g.rel.cast(), g.pid, g.klo, g.e.as_mut_ptr().cast());
                    arg.flag = trail_open(&mut g.t, g.rel, g.e.as_ptr().cast(), None);
                } else if op == 5 {
                    trail_free(&mut g.t);
                    if !g.live.is_null() {
                        sift_host_free(g.live);
                        g.live = ptr::null_mut();
                    }
                    if !g.parts.is_null() {
                        sift_host_free(g.parts);
                        g.parts = ptr::null_mut();
                    }
                } else if op == 6 {
                    g.src = CSiftColDeltaPageSource {
                        ctx: (&raw mut g.t).cast(),
                        npages: g.t.npages,
                        page: trail_page_cb,
                        skip: 0,
                    };
                    g.parts = sift_pg_cd_manifest_read_parts(g.rel, g.e.as_ptr().cast(), &mut g.np);
                    g.live = sift_col_delta_sorted_gens(g.parts, g.np);
                    sift_pg_cd_hc_new_on_stack(g.ofx, &mut g.hc, &mut g.hz);
                    let freeze = sift_pg_cd_rel_is_index(&*g.rel);
                    sift_col_delta_compact_stream(
                        &g.src,
                        &[],
                        sift_pg_base::guard::opt_slice(g.live, g.np.max(0) as usize),
                        &g.hz,
                        u32::MAX,
                        freeze,
                        &mut g.plan,
                    );
                    arg.u32_a = g.plan.ncarry as u32;
                    arg.u64_a = g.plan.stripped;
                    arg.u32_b = g.plan.ndropped as u32;
                } else if op == 7 {
                    sift_col_delta_compact_plan_free(&mut g.plan);
                } else if op == 8 {
                    let mut nr = 0;
                    let mut ndir = 0;
                    let rl = sift_rs_trail_extents(g.t.rs.cast(), 0, 0, &mut nr);
                    let db = sift_rs_trail_copy_dir_blks(g.t.rs.cast(), &mut ndir);
                    sift_pg_cd_gc_commit_empty(g.rel, g.pid, g.e.as_ptr().cast(), rl, nr, db, ndir);
                    sift_pg_base::guard::free_opt(db);
                    sift_pg_base::guard::free_opt(rl);
                } else if op == 9 {
                    let none = CSiftColDeltaAnchor { delta_head_blkno: u32::MAX, ..Default::default() };
                    sift_pg_cd_gc_replace_segment(g.rel, g.e.as_ptr().cast(), g.t.rs, &g.src, &g.plan, &none);
                } else if op == 10 {
                    let mut pages = 0;
                    g.shrink_prefix = CSiftColDeltaAnchor { delta_head_blkno: u32::MAX, ..Default::default() };
                    let ndir = sift_rs_trail_info(g.t.rs.cast()).ndir;
                    if ndir > 1 {
                        let mut lo = 0;
                        let mut hi = 0;
                        let mut dir_pg: [c_char; 8192] = [0; 8192];
                        let blk0 = sift_rs_trail_dir_blk_at(g.t.rs.cast(), 0);
                        let mut why = (g.t.reader.read_dir)(g.t.reader.ctx, blk0, dir_pg.as_mut_ptr());
                        if why.is_null() {
                            why = sift_cddir_page_span(dir_pg.as_ptr(), g.t.npages, true, &mut lo, &mut hi);
                        }
                        if !why.is_null() {
                            sift_pg_cd_corrupt_why(g.rel, why, g.pid);
                        }
                        sift_rs_trail_set_from(
                            g.t.rs.cast::<sift_table_f2::col_delta::trail::TrailState>().as_mut(),
                            lo,
                        );
                        sift_pg_cd_manifest_read_cd(g.rel, g.e.as_ptr().cast(), &mut g.shrink_prefix);
                        g.shrink_prefix.delta_head_blkno = sift_rs_trail_dir_blk_at(g.t.rs.cast(), 1);
                        g.shrink_prefix.npages = lo as u16;
                        g.src.npages = hi - lo;
                        sift_col_delta_compact_plan_free(&mut g.plan);
                        sift_col_delta_compact_stream(
                            &g.src,
                            &[],
                            sift_pg_base::guard::opt_slice(g.live, g.np.max(0) as usize),
                            &g.hz,
                            u32::MAX,
                            false,
                            &mut g.plan,
                        );
                        if g.plan.ndropped == 0 {
                            arg.flag = false;
                            return Ok(());
                        }
                    }
                    let carry = sift_col_delta_carry_begin(count_page_cb, (&raw mut pages).cast());
                    let next_fxid = sift_pg_cd_read_next_fxid().value;
                    crate::common::tbl_pg_void(ptr::null_mut(), || {
                        sift_rs_col_delta_carry_feed(&mut *carry, &g.plan, &g.src, next_fxid, ptr::null())?;
                        sift_rs_col_delta_carry_end(carry)
                    });
                    arg.flag = true;
                    arg.i32_a = g.src.npages;
                    arg.i32_b = pages;
                } else if op == 11 {
                    sift_pg_cd_gc_replace_segment(
                        g.rel,
                        g.e.as_ptr().cast(),
                        g.t.rs,
                        &g.src,
                        &g.plan,
                        &g.shrink_prefix,
                    );
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe fn cdfo_gc_run_rs(
    rel: *mut HostRel,
    pid: u64,
    klo: *const u8,
    ofx: u64,
    out: *mut CSiftColDeltaGc,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut g = GcHostCtx {
            rel,
            pid,
            ofx,
            klo,
            e: [0; 256],
            t: crate::cd::fold_orch::Trail::default(),
            src: CSiftColDeltaPageSource { ctx: ptr::null_mut(), npages: 0, page: trail_page_cb, skip: 0 },
            plan: <CSiftColDeltaCompactPlan as sift_pg_base::zero::FromZeros>::new_zeroed(),
            parts: ptr::null_mut(),
            live: ptr::null_mut(),
            np: 0,
            hc: ptr::null_mut(),
            hz: CSiftColDeltaHorizon { ctx: ptr::null_mut(), status: dummy_hz },
            shrink_prefix: crate::cd::xlog::CSiftColDeltaAnchor::default(),
        };
        sift_rs_cdfo_gc_run((&raw mut g).cast(), gc_op_cb, &mut (*out).gone, &mut (*out).bytes_written)
    }
}
/// Oldest writer of the column deltas of a partition, 0 without one, or `None` when a page does not tell.
pub unsafe fn sift_rs_col_delta_oldest(
    rel: *mut HostRel,
    entry: *const c_void,
) -> Result<Option<u64>, sift_host::SiftError> {
    unsafe {
        let mut t = Trail::default();
        if !trail_open(&mut t, rel, entry, None) {
            return Ok(Some(0));
        }
        let info = sift_rs_trail_info(t.rs.cast());
        let oldest =
            if info.min_xid_hidden { oldest_record_writer(&mut t, info.npages) } else { Ok(Some(info.min_xid)) };
        trail_free(&mut t);
        oldest
    }
}
unsafe fn oldest_record_writer(t: &mut Trail, npages: c_int) -> Result<Option<u64>, sift_host::SiftError> {
    let mut oldest = 0;
    for i in 0..npages {
        unsafe {
            let read = sift_rs_trail_read_page(t.rs.cast(), i, trail_read_blk_cb, ptr::from_mut(t).cast())?;
            if !read.why.is_null() {
                return Ok(None);
            }
            let (_, mut it) = init_page_recs(read.page, true);
            let (mut rec, mut h) = (ptr::null(), SiftColDeltaEntryHdr::default());
            while sift_col_delta_recs_next(&mut it, &mut rec, &mut h) {
                if !xid_is_valid(h.xmin) {
                    return Ok(None);
                }
                oldest = fxid_older(oldest, xid_fxid_at(sift_f2d_read_next_fxid(), h.xmin));
            }
            if it.p < it.end {
                return Ok(None);
            }
        }
    }
    Ok(Some(oldest))
}
pub unsafe fn cdfo_fold_gens_collect_rs(
    rel: *mut HostRel,
    entry: *const c_void,
    parts: *const c_void,
    np: c_int,
    hz_u64: u64,
    fs: bool,
) -> Result<(*mut CFoldDensity, c_int), sift_host::SiftError> {
    unsafe {
        let mut a = crate::cd::xlog::CSiftColDeltaAnchor::default();
        sift_pg_cd_manifest_read_cd(rel, entry, &mut a);
        let mut t = crate::cd::fold_orch::Trail::default();
        let pid = sift_pg_cd_entry_part_id(entry.cast());
        if (fs || sift_pg_cd_fold_due(rel, &a, entry.cast())) && trail_open_anchor(&mut t, rel, pid, a, None) {
            let mut pin = vec![CPartDensityIn { part_gen: 0, nbytes: 0, is_remote: false }; np.max(1) as usize];
            sift_pg_cd_fill_density_in(parts.cast(), np, pin.as_mut_ptr());
            let mut hc = ptr::null_mut();
            let mut hz = CSiftColDeltaHorizon { ctx: ptr::null_mut(), status: dummy_hz };
            sift_pg_cd_hc_new_on_stack(hz_u64, &mut hc, &mut hz);
            let (rank_eng, nrank, why) = sift_rs_cdfo_fold_gens_collect(
                t.rs,
                opt_slice(pin.as_ptr(), np.max(0) as usize),
                &hz,
                trail_read_blk_cb,
                (&raw mut t).cast(),
            )?;
            trail_free(&mut t);
            if !why.is_null() {
                sift_pg_cd_corrupt_why(rel, why, pid);
            }
            return Ok((rank_eng, nrank));
        }
    }
    Ok((ptr::null_mut(), 0))
}
#[cfg(feature = "testing")]
pub unsafe fn sift_tbl_cd_test_classify_entry(rel: *mut HostRel, e: *const c_void, hz: CFullTransactionId) -> i64 {
    unsafe {
        let mut t = crate::cd::fold_orch::Trail::default();
        if !trail_open(&mut t, rel, e, None) {
            return 0;
        }
        let bytes = sift_pg_cd_test_classify_bytes(
            rel,
            e.cast(),
            hz.value,
            t.rs,
            t.npages,
            trail_page_at_cb,
            (&raw mut t).cast(),
        );
        trail_free(&mut t);
        bytes
    }
}
pub unsafe extern "C" fn sift_tbl_cd_fo_prepare(
    fold: *mut FoldState,
    pid: u64,
    klo: *const u8,
    out: *const c_void,
    nout: c_int,
) {
    unsafe {
        let f = &mut *fold;
        sift_col_delta_fold_idx_reset(f.idx);
        trail_free(&mut f.trail);
        sift_tbl_cd_fresh_entry_into(f.rel.cast(), pid, klo, f.pre_entry);
        if !trail_open(&mut f.pre, f.rel, f.pre_entry, None) {
            return;
        }
        let src = CSiftColDeltaPageSource {
            ctx: (&raw mut f.pre).cast(),
            npages: f.pre.npages,
            page: trail_page_cb,
            skip: 0,
        };
        let parts = sift_pg_cd_manifest_read_parts(f.rel, f.pre_entry, &mut f.pre_nlive);
        f.pre_live = sift_col_delta_sorted_gens(parts, f.pre_nlive);
        sift_pg_base::guard::free_opt(parts);
        sift_pg_cd_fo_hz_reinit(f.hc.cast());
        let mut plan = <CSiftColDeltaCompactPlan as sift_pg_base::zero::FromZeros>::new_zeroed();
        sift_col_delta_compact_stream(
            &src,
            &f.gens,
            sift_pg_base::guard::opt_slice(f.pre_live, f.pre_nlive.max(0) as usize),
            &f.hz,
            f.nrecords,
            false,
            &mut plan,
        );
        if plan.nfolded == 0 && plan.ndropped == 0 && plan.nwant == 0 {
            sift_col_delta_compact_plan_free(&mut plan);
            trail_free(&mut f.pre);
            return;
        }
        f.out = sift_col_delta_chain_out_begin(f.rel.cast(), f.pre_entry, &mut f.new_anchor);
        f.stripped = plan.stripped;
        if !fo_carry_plan(f, pid, out, nout, &plan, &src, sift_pg_cd_read_next_fxid()) {
            sift_tbl_cd_fo_finish(fold, false, sift_pg_cd_holdoff());
        }
        sift_col_delta_compact_plan_free(&mut plan);
        sift_pg_cd_fo_prepare_check(!f.out.is_null(), f.new_anchor.npages);
    }
}
pub unsafe extern "C" fn sift_tbl_cd_fo_commit(
    fold: *mut FoldState,
    e: *const c_void,
    parts: *const c_void,
    np: c_int,
    out: *const c_void,
    nout: c_int,
    edit: *mut c_void,
    rel_ext: *mut *mut CSiftExtent,
    nrel: *mut c_int,
    stripped: *mut CFullTransactionId,
) -> bool {
    unsafe {
        let f = &mut *fold;
        let next = sift_pg_cd_read_next_fxid();
        sift_col_delta_fold_idx_reset(f.idx);
        trail_free(&mut f.trail);
        let mut t = crate::cd::fold_orch::Trail::default();
        let pre_ref = if !f.out.is_null() { Some(&f.pre) } else { None };
        if !trail_open(&mut t, f.rel, e, pre_ref) {
            sift_tbl_cd_fo_finish(fold, false, sift_pg_cd_holdoff());
            return true;
        }
        let live = sift_col_delta_sorted_gens(parts, np);
        let prefix_held = sift_rs_trail_info(t.rs.cast()).prefix_held;
        if !f.out.is_null()
            && (!prefix_held
                || !sift_rs_all_gens_present_sorted(
                    opt_slice(f.pre_live, f.pre_nlive.max(0) as usize),
                    opt_slice(live, np.max(0) as usize),
                ))
        {
            sift_tbl_cd_fo_finish(fold, false, sift_pg_cd_holdoff());
        }
        sift_pg_cd_fo_hz_reinit(f.hc.cast());
        let mut src =
            CSiftColDeltaPageSource { ctx: (&raw mut t).cast(), npages: t.npages, page: trail_page_cb, skip: 0 };
        let mut fl = f.nrecords;
        if !f.out.is_null() {
            let t_from = f.pre.npages - 1;
            let mut skip_n = 0u32;
            let _ = sift_rs_trail_page_meta(f.pre.rs.cast(), t_from, &mut skip_n);
            sift_rs_trail_set_from(t.rs.cast::<sift_table_f2::col_delta::trail::TrailState>().as_mut(), t_from);
            src = CSiftColDeltaPageSource {
                ctx: (&raw mut t).cast(),
                npages: t.npages - t_from,
                page: trail_page_cb,
                skip: skip_n,
            };
            fl = 0;
        }
        let mut plan = CSiftColDeltaCompactPlan::default();
        sift_col_delta_compact_stream(
            &src,
            &f.gens,
            sift_pg_base::guard::opt_slice(live, np.max(0) as usize),
            &f.hz,
            fl,
            false,
            &mut plan,
        );
        let mut rw = true;
        let mut pl = true;
        if f.out.is_null() && plan.nfolded == 0 && plan.ndropped == 0 && plan.nwant == 0 {
            sift_col_delta_compact_plan_free(&mut plan);
            rw = false;
        } else {
            if f.out.is_null() {
                f.out = sift_col_delta_chain_out_begin(f.rel.cast(), e, &mut f.new_anchor);
            }
            f.stripped = f.stripped.max(plan.stripped);
            pl = fo_carry_plan(f, sift_pg_cd_entry_part_id(e.cast()), out, nout, &plan, &src, next);
            sift_rs_trail_set_from(t.rs.cast::<sift_table_f2::col_delta::trail::TrailState>().as_mut(), 0);
            sift_col_delta_compact_plan_free(&mut plan);
        }
        sift_host_free(live);
        if !rw || !pl {
            sift_tbl_cd_fo_finish(fold, false, sift_pg_cd_holdoff());
            trail_free(&mut t);
            return pl;
        }
        sift_col_delta_chain_out_seal(f.out);
        trail_free(&mut f.pre);
        let mut nf = 0;
        let fr = sift_rs_trail_extents(t.rs.cast(), 0, 0, &mut nf);
        let mut ndir = 0;
        let db = sift_rs_trail_copy_dir_blks(t.rs.cast(), &mut ndir);
        sift_pg_cd_fo_commit_edit(crate::leaf::cd_fold::CdFoCommitEditReq {
            edit_p: edit.cast(),
            na: &f.new_anchor,
            rel: rel_ext,
            nrel,
            fr,
            nf,
            db,
            ndir,
            stripped,
            f_str: f.stripped,
        });
        sift_pg_base::guard::free_opt(fr);
        trail_free(&mut t);
        true
    }
}
