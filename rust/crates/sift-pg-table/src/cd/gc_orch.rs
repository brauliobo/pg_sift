//! Rust orchestration for `col_delta` GC (`gc_op`), `min_xid`, `fold_gens_collect`,
//! and `sift_test_delta_maintenance`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::cd::api::{
    sift_col_delta_compact_carry, sift_col_delta_compact_stream, sift_col_delta_freeze_plan,
    sift_col_delta_sorted_gens,
};
use crate::cd::api_io::sift_tbl_cd_fresh_entry_into;
use crate::cd::bridge::sift_rs_all_gens_present_sorted;
use crate::cd::compact::{
    CSiftColDeltaBatch, CSiftColDeltaCompactPlan, CSiftColDeltaHorizon, CSiftColDeltaPageSource,
    sift_col_delta_compact_plan_free,
};
use crate::cd::delta_events::sift_col_delta_fold_idx_reset;
use crate::cd::dir_cov_pg::{CSiftExtent, sift_cddir_page_span};
use crate::cd::fold::{CFoldDensity, CSiftColDeltaGc};
use crate::cd::fold_engine::{
    CGcOpArg, CPartDensityIn, sift_rs_cdfo_fold_gens_collect, sift_rs_cdfo_gc_run,
};
use crate::cd::fold_orch::{
    FoldState, Trail, dummy_hz, fo_carry_plan, sift_pg_cd_corrupt_why, sift_pg_cd_entry_part_id,
    sift_pg_cd_fill_density_in, sift_pg_cd_fo_commit_edit, sift_pg_cd_fo_hz_reinit,
    sift_pg_cd_fo_prepare_check, sift_pg_cd_fold_due, sift_pg_cd_gc_commit_empty,
    sift_pg_cd_gc_replace_segment, sift_pg_cd_hc_new_on_stack, sift_pg_cd_holdoff,
    sift_pg_cd_manifest_read_cd, sift_pg_cd_manifest_read_parts, sift_pg_cd_part_lock,
    sift_pg_cd_part_unlock, sift_pg_cd_read_next_fxid, sift_pg_cd_rel_is_index,
    sift_pg_cd_xlog_pages_written, sift_tbl_cd_fo_finish, trail_free, trail_open,
    trail_open_anchor, trail_page_cb, trail_read_blk_cb,
};
#[cfg(feature = "testing")]
use crate::cd::fold_orch::{sift_pg_cd_test_classify_bytes, trail_page_at_cb};
use crate::cd::orch::{sift_col_delta_chain_out_begin, sift_col_delta_chain_out_seal};
use crate::cd::trail::{
    sift_rs_trail_copy_dir_blks, sift_rs_trail_dir_blk_at, sift_rs_trail_extents,
    sift_rs_trail_info, sift_rs_trail_page_meta, sift_rs_trail_set_from,
};
use crate::cd::xlog::CSiftColDeltaAnchor;
use sift_pg_base::c_host::sift_host_free;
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
    // SAFETY: increments caller's page count and frees batch.
    unsafe {
        *ctx.cast::<c_int>() += 1;
        crate::host::sift_col_delta_batch_free(page);
    }
}

unsafe extern "C" fn gc_op_cb(
    ctx: *mut c_void,
    op: c_int,
    a: *mut CGcOpArg,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if op == 12 {
        // SAFETY: reads WAL page counter.
        unsafe { (*a).u64_a = sift_pg_cd_xlog_pages_written() };
        return SiftStatus::Ok;
    }
    {
        let _f = || {
            // SAFETY: executes GC host step on active `GcHostCtx`.
            unsafe {
                let g = &mut *ctx.cast::<GcHostCtx>();
                let arg = &mut *a;
                if op == 1 {
                    arg.flag = sift_pg_cd_part_lock(g.rel, g.pid, 1, true, true);
                } else if op == 2 {
                    let _ = sift_pg_cd_part_lock(g.rel, g.pid, 0, true, false);
                } else if op == 3 {
                    sift_pg_cd_part_unlock(g.rel, g.pid, 0, true);
                    sift_pg_cd_part_unlock(g.rel, g.pid, 1, true);
                } else if op == 4 {
                    sift_tbl_cd_fresh_entry_into(
                        g.rel.cast(),
                        g.pid,
                        g.klo,
                        g.e.as_mut_ptr().cast(),
                    );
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
                    if sift_pg_cd_rel_is_index(g.rel) {
                        sift_col_delta_freeze_plan(&g.src, g.live, g.np, &g.hz, &mut g.plan);
                    } else {
                        sift_col_delta_compact_stream(
                            &g.src,
                            ptr::null(),
                            0,
                            g.live,
                            g.np,
                            &g.hz,
                            u32::MAX,
                            &mut g.plan,
                        );
                    }
                    arg.u32_a = g.plan.ncarry as u32;
                    arg.u64_a = g.plan.stripped;
                    arg.u32_b = g.plan.ndropped as u32;
                } else if op == 7 {
                    sift_col_delta_compact_plan_free(&mut g.plan);
                } else if op == 8 {
                    let mut nr = 0;
                    let mut ndir = 0;
                    let rl = sift_rs_trail_extents(g.t.rs, 0, 0, &mut nr);
                    let db = sift_rs_trail_copy_dir_blks(g.t.rs, &mut ndir);
                    sift_pg_cd_gc_commit_empty(g.rel, g.pid, g.e.as_ptr().cast(), rl, nr, db, ndir);
                    if !db.is_null() {
                        sift_host_free(db);
                    }
                    if !rl.is_null() {
                        sift_host_free(rl);
                    }
                } else if op == 9 {
                    let none = CSiftColDeltaAnchor {
                        delta_head_blkno: u32::MAX,
                        ..Default::default()
                    };
                    sift_pg_cd_gc_replace_segment(
                        g.rel,
                        g.e.as_ptr().cast(),
                        g.t.rs,
                        &g.src,
                        &g.plan,
                        &none,
                    );
                } else if op == 10 {
                    let mut ndir = 0;
                    let mut pages = 0;
                    g.shrink_prefix = CSiftColDeltaAnchor {
                        delta_head_blkno: u32::MAX,
                        ..Default::default()
                    };
                    sift_rs_trail_info(
                        g.t.rs,
                        ptr::null_mut(),
                        &mut ndir,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                    if ndir > 1 {
                        let mut lo = 0;
                        let mut hi = 0;
                        let mut dir_pg: [c_char; 8192] = [0; 8192];
                        let blk0 = sift_rs_trail_dir_blk_at(g.t.rs, 0);
                        let mut why =
                            (g.t.reader.read_dir)(g.t.reader.ctx, blk0, dir_pg.as_mut_ptr());
                        if why.is_null() {
                            why = sift_cddir_page_span(
                                dir_pg.as_ptr(),
                                g.t.npages,
                                true,
                                &mut lo,
                                &mut hi,
                            );
                        }
                        if !why.is_null() {
                            sift_pg_cd_corrupt_why(g.rel, why, g.pid);
                        }
                        sift_rs_trail_set_from(g.t.rs, lo);
                        sift_pg_cd_manifest_read_cd(
                            g.rel,
                            g.e.as_ptr().cast(),
                            &mut g.shrink_prefix,
                        );
                        g.shrink_prefix.delta_head_blkno = sift_rs_trail_dir_blk_at(g.t.rs, 1);
                        g.shrink_prefix.npages = lo as u16;
                        g.src.npages = hi - lo;
                        sift_col_delta_compact_plan_free(&mut g.plan);
                        sift_col_delta_compact_stream(
                            &g.src,
                            ptr::null(),
                            0,
                            g.live,
                            g.np,
                            &g.hz,
                            u32::MAX,
                            &mut g.plan,
                        );
                        if g.plan.ndropped == 0 {
                            arg.flag = false;
                            return Ok(());
                        }
                    }
                    sift_col_delta_compact_carry(
                        &g.plan,
                        &g.src,
                        sift_pg_cd_read_next_fxid(),
                        ptr::null(),
                        count_page_cb,
                        (&raw mut pages).cast(),
                    );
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
            }
            Ok(())
        };
        unsafe { crate::guard::run_ffi(err, _f) }
    }
}

pub unsafe fn cdfo_gc_run_rs(
    rel: *mut HostRel,
    pid: u64,
    klo: *const u8,
    ofx: u64,
    out: *mut CSiftColDeltaGc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs GC engine with stack `GcHostCtx`.
    unsafe {
        let mut g = GcHostCtx {
            rel,
            pid,
            ofx,
            klo,
            e: [0; 256],
            t: crate::cd::fold_orch::Trail::default(),
            src: CSiftColDeltaPageSource {
                ctx: ptr::null_mut(),
                npages: 0,
                page: trail_page_cb,
                skip: 0,
            },
            plan: core::mem::MaybeUninit::zeroed().assume_init(),
            parts: ptr::null_mut(),
            live: ptr::null_mut(),
            np: 0,
            hc: ptr::null_mut(),
            hz: CSiftColDeltaHorizon {
                ctx: ptr::null_mut(),
                status: dummy_hz,
            },
            shrink_prefix: crate::cd::xlog::CSiftColDeltaAnchor::default(),
        };
        crate::guard::run_ffi(err, || {
            sift_rs_cdfo_gc_run(
                (&raw mut g).cast(),
                gc_op_cb,
                &mut (*out).gone,
                &mut (*out).bytes_written,
            )
        })
    }
}

pub unsafe fn cdfo_min_xid_rs(
    rel: *mut HostRel,
    entry: *const c_void,
    out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: opens trail and reads min_xid.
    unsafe {
        let mut t = crate::cd::fold_orch::Trail::default();
        if !trail_open(&mut t, rel, entry, None) {
            *out = 0;
        } else {
            sift_rs_trail_info(
                t.rs,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                out,
                ptr::null_mut(),
            );
            trail_free(&mut t);
        }
    }
    Ok(())
}

pub unsafe fn cdfo_fold_gens_collect_rs(
    rel: *mut HostRel,
    entry: *const c_void,
    parts: *const c_void,
    np: c_int,
    hz_u64: u64,
    fs: bool,
    orank: &mut *mut CFoldDensity,
    onr: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: reads anchor, checks fold due, opens trail, and collects densities.
    unsafe {
        let mut a = crate::cd::xlog::CSiftColDeltaAnchor::default();
        sift_pg_cd_manifest_read_cd(rel, entry, &mut a);
        *orank = ptr::null_mut();
        *onr = 0;
        let mut t = crate::cd::fold_orch::Trail::default();
        let pid = sift_pg_cd_entry_part_id(entry);
        if (fs || sift_pg_cd_fold_due(rel, &a, entry))
            && trail_open_anchor(&mut t, rel, pid, a, None)
        {
            let mut pin = vec![
                CPartDensityIn {
                    part_gen: 0,
                    nbytes: 0,
                    is_remote: false,
                };
                np.max(1) as usize
            ];
            sift_pg_cd_fill_density_in(parts, np, pin.as_mut_ptr());
            let mut hc = ptr::null_mut();
            let mut hz = CSiftColDeltaHorizon {
                ctx: ptr::null_mut(),
                status: dummy_hz,
            };
            sift_pg_cd_hc_new_on_stack(hz_u64, &mut hc, &mut hz);
            let mut why = ptr::null();
            let mut rank_eng = ptr::null_mut();
            sift_rs_cdfo_fold_gens_collect(
                t.rs,
                pin.as_ptr(),
                np,
                (&raw const hz),
                trail_read_blk_cb,
                (&raw mut t).cast(),
                &mut rank_eng,
                onr,
                &mut why,
            )?;
            *orank = rank_eng;
            trail_free(&mut t);
            if !why.is_null() {
                sift_pg_cd_corrupt_why(rel, why, pid);
            }
        }
    }
    Ok(())
}

/// Test helper for `sift_test_delta_maintenance` classification mode (replaces `fold_test.h`).
///
/// # Safety
/// `rel` and `e` must be valid.
#[cfg(feature = "testing")]
pub unsafe fn sift_tbl_cd_test_classify_entry(
    rel: *mut HostRel,
    e: *const c_void,
    hz: CFullTransactionId,
) -> i64 {
    // SAFETY: opens trail and runs classification memory measurement.
    unsafe {
        let mut t = crate::cd::fold_orch::Trail::default();
        if !trail_open(&mut t, rel, e, None) {
            return 0;
        }
        let bytes = sift_pg_cd_test_classify_bytes(
            rel,
            e,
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
    fold: *mut c_void,
    pid: u64,
    klo: *const u8,
    out: *const c_void,
    nout: c_int,
) {
    // SAFETY: pre-builds carried chain before acquiring partition lock.
    unsafe {
        let f = &mut *fold.cast::<FoldState>();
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
        if !parts.is_null() {
            sift_host_free(parts);
        }
        sift_pg_cd_fo_hz_reinit(f.hc);
        let mut plan = core::mem::MaybeUninit::<CSiftColDeltaCompactPlan>::zeroed().assume_init();
        sift_col_delta_compact_stream(
            &src,
            f.gens.as_ptr(),
            f.gens.len() as c_int,
            f.pre_live,
            f.pre_nlive,
            &f.hz,
            f.nrecords,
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

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_cd_fo_commit(
    fold: *mut c_void,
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
    // SAFETY: commits prepared or fresh carried chain under partition lock.
    unsafe {
        let f = &mut *fold.cast::<FoldState>();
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
        let mut prefix_held = false;
        sift_rs_trail_info(
            t.rs,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut prefix_held,
        );
        if !f.out.is_null()
            && (!prefix_held || !sift_rs_all_gens_present_sorted(f.pre_live, f.pre_nlive, live, np))
        {
            sift_tbl_cd_fo_finish(fold, false, sift_pg_cd_holdoff());
        }
        sift_pg_cd_fo_hz_reinit(f.hc);
        let mut src = CSiftColDeltaPageSource {
            ctx: (&raw mut t).cast(),
            npages: t.npages,
            page: trail_page_cb,
            skip: 0,
        };
        let mut fl = f.nrecords;
        if !f.out.is_null() {
            let t_from = f.pre.npages - 1;
            let mut skip_n = 0u32;
            let _ = sift_rs_trail_page_meta(f.pre.rs, t_from, &mut skip_n);
            sift_rs_trail_set_from(t.rs, t_from);
            src = CSiftColDeltaPageSource {
                ctx: (&raw mut t).cast(),
                npages: t.npages - t_from,
                page: trail_page_cb,
                skip: skip_n,
            };
            fl = 0;
        }
        let mut plan = core::mem::MaybeUninit::<CSiftColDeltaCompactPlan>::zeroed().assume_init();
        sift_col_delta_compact_stream(
            &src,
            f.gens.as_ptr(),
            f.gens.len() as c_int,
            live,
            np,
            &f.hz,
            fl,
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
            pl = fo_carry_plan(f, sift_pg_cd_entry_part_id(e), out, nout, &plan, &src, next);
            sift_rs_trail_set_from(t.rs, 0);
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
        let fr = sift_rs_trail_extents(t.rs, 0, 0, &mut nf);
        let mut ndir = 0;
        let db = sift_rs_trail_copy_dir_blks(t.rs, &mut ndir);
        sift_pg_cd_fo_commit_edit(
            edit,
            &f.new_anchor,
            rel_ext,
            nrel,
            fr,
            nf,
            db,
            ndir,
            stripped,
            f.stripped,
        );
        if !fr.is_null() {
            sift_host_free(fr);
        }
        trail_free(&mut t);
        true
    }
}
