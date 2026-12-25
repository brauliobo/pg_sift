//! Direct C-ABI entrypoints for `col_delta` EPQ, watch, walk_reverse, fold_idx, and foreign writers.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::RelFileLocator;

use crate::flip4_table_f2::cd_epq::{
    CSiftColDeltaLast, sift_epq_ack_drop_unscoped, sift_rs_epq_ack_record,
};
use crate::flip4_table_f2::cd_fold_idx::{
    SiftRsFoldIdx, sift_rs_fold_idx_drop, sift_rs_fold_idx_gran_build,
    sift_rs_fold_idx_gran_digest, sift_rs_fold_idx_gran_state_from_gm, sift_rs_fold_idx_info,
    sift_rs_fold_idx_new, sift_rs_fold_idx_win_probe, sift_rs_fold_idx_win_set,
};
use crate::flip4_table_f2::cd_foreign::{
    CSiftColDeltaEntryHdr as ForeignEntryHdr, sift_rs_foreign_begin_follow, sift_rs_foreign_finish,
    sift_rs_foreign_prepare, sift_rs_foreign_reset_active, sift_rs_foreign_scan_writers,
    sift_rs_foreign_visit_page_recs,
};
use crate::flip4_table_f2::cd_watch::{
    CSiftColDeltaWatchRead, sift_col_delta_watch_release, sift_rs_col_delta_watch_matches_fields,
    sift_rs_col_delta_watch_set, sift_rs_walk_reverse_run, sift_rs_watch_read_run,
};
use crate::r3_f2_fm_ffi::col_delta_overlay::CSiftColDeltaCollector;
use crate::r3_f2_fm_ffi::col_delta_overlay::iter::sift_col_delta_gran_map;
use crate::r3_tbl2_ffi::cd_api_io::CSiftColDeltaDiskReader;
use crate::r3_tbl2_ffi::cd_dir_cov::{
    CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftColDeltaPrune,
};
use crate::r3_tbl2_ffi::cd_mapcache::CSiftColDeltaWatch;
use crate::r3_tbl2_ffi::cd_point::CSiftColDeltaTarget;
use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor;
use crate::r3_tbl2_ffi::rs_out;
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;

use crate::r3_tbl2_ffi::pg_leaf::cd_exec::sift_col_delta_disk_reader;
use crate::r3_tbl2_ffi::pg_leaf::cd_fold::{
    cd_corrupt_chain as sift_pg_cd_corrupt_chain,
    cd_entry_watch_fields as sift_pg_cd_entry_watch_fields,
    cd_epq_arm_xact as sift_pg_cd_epq_arm_xact,
    cd_fold_collect_rec_try as sift_pg_cd_fold_collect_rec_try,
    cd_fold_idx_alloc_cx as sift_pg_cd_fold_idx_alloc_cx,
    cd_fold_page_read_try as sift_pg_cd_fold_page_read_try,
    cd_foreign_emit_one as sift_pg_cd_foreign_emit_one, cd_foreign_env as sift_pg_cd_foreign_env,
    cd_foreign_finish_commit as sift_pg_cd_foreign_finish_commit,
    cd_foreign_visit_hooks as sift_pg_cd_foreign_visit_hooks,
    cd_mcxt_reset as sift_pg_cd_mcxt_reset, cd_mcxt_switch as sift_pg_cd_mcxt_switch,
    cd_own as sift_pg_cd_own, cd_phase_visit as sift_pg_cd_phase_visit,
    cd_rel_loc as sift_pg_cd_rel_loc, cd_snap_mvcc_cid as sift_pg_cd_snap_mvcc_cid,
    cd_walk_rev_read_try as sift_pg_cd_walk_rev_read_try,
    cd_walk_rev_visit_try as sift_pg_cd_walk_rev_visit_try,
    cd_watch_read_page_try as sift_pg_cd_watch_read_page_try,
    cd_watch_visit_try as sift_pg_cd_watch_visit_try, cd_xid_precedes as sift_pg_cd_xid_precedes,
};

/* =========================================================================
 * 3. EPQ, Watch, Walk-Reverse, FoldIdx, Foreign direct C-ABI exports
 * ========================================================================= */

/// # Safety
/// `loc` and `seen` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epq_ack_record(
    loc: *const RelFileLocator,
    tid: u64,
    cid: u32,
    seen: *const CSiftColDeltaLast,
) {
    // SAFETY: ensures TopTransactionContext reset callback is armed and records ACK.
    unsafe {
        sift_pg_cd_epq_arm_xact();
        let _ = sift_rs_epq_ack_record(loc, tid, cid, seen);
    }
}

/// # Safety
/// `rel` must be valid; `snap` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epq_ack_on_mvcc_fetch(rel: *mut c_void, snap: *mut c_void, tid: u64) {
    let mut cid = 0u32;
    // SAFETY: checks MVCC snapshot and drops unscoped ACK.
    unsafe {
        if !snap.is_null() && sift_pg_cd_snap_mvcc_cid(snap, &mut cid) {
            let loc = sift_pg_cd_rel_loc(rel);
            sift_epq_ack_drop_unscoped(&loc, tid, cid);
        }
    }
}

/// # Safety
/// `w`, `entry`, and `a` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_watch_matches(
    w: *const CSiftColDeltaWatch,
    entry: *const c_void,
    a: *const CSiftColDeltaAnchor,
) -> bool {
    let mut pid = 0u64;
    let mut mblk = 0u32;
    let mut mgen = 0u64;
    let mut tblk = 0u32;
    // SAFETY: reads entry fields and anchor npages.
    unsafe {
        sift_pg_cd_entry_watch_fields(entry, &mut pid, &mut mblk, &mut mgen, &mut tblk);
        sift_rs_col_delta_watch_matches_fields(
            w.cast(),
            mblk,
            mgen,
            tblk,
            (*a).delta_head_blkno,
            c_int::from((*a).npages),
        )
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_watch_read` C signature.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_delta_watch_read(
    rel: *mut c_void,
    entry: *const c_void,
    a: *const CSiftColDeltaAnchor,
    entries: *const CSiftColDeltaDirEntry,
    manifest_ver: u64,
    w: *const CSiftColDeltaWatch,
    prune: *const CSiftColDeltaPrune,
    visit: *mut c_void,
    arg: *mut c_void,
    r: *mut CSiftColDeltaWatchRead,
) -> bool {
    let mut pid = 0u64;
    let mut mblk = 0u32;
    let mut mgen = 0u64;
    let mut tblk = 0u32;
    // SAFETY: builds disk reader and runs watch_read via `rs_out`.
    unsafe {
        sift_pg_cd_entry_watch_fields(entry, &mut pid, &mut mblk, &mut mgen, &mut tblk);
        let mut d = CSiftColDeltaDiskReader {
            rel,
            part_id: pid as u32,
            snap_manifest_ver: manifest_ver,
            head_mask: ptr::null_mut(),
        };
        let reader = sift_col_delta_disk_reader(&mut d);
        rs_out(rel, false, |ok, eb| {
            sift_rs_watch_read_run(
                mblk,
                mgen,
                tblk,
                a.cast(),
                entries.cast(),
                w.cast(),
                prune.cast(),
                (&raw const reader).cast(),
                sift_pg_cd_watch_read_page_try,
                sift_pg_cd_watch_visit_try,
                visit,
                arg,
                r,
                ok,
                eb,
            )
        })
    }
}

/// # Safety
/// `w`, `a`, and `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_watch_set(
    w: *mut CSiftColDeltaWatch,
    a: *const CSiftColDeltaAnchor,
    r: *const CSiftColDeltaWatchRead,
) {
    // SAFETY: updates watch from anchor npages and watch read result.
    unsafe { sift_rs_col_delta_watch_set(w.cast(), c_int::from((*a).npages), r) };
}

/// # Safety
/// Pointers must match `sift_col_delta_walk_reverse` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_walk_reverse(
    anchor: *const CSiftColDeltaAnchor,
    reader: *const CSiftColDeltaPageReader,
    visit: *mut c_void,
    arg: *mut c_void,
) -> *const c_char {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(ptr::null_mut(), ptr::null(), |why, eb| {
            sift_rs_walk_reverse_run(
                anchor.cast(),
                reader.cast(),
                sift_pg_cd_walk_rev_read_try,
                sift_pg_cd_walk_rev_visit_try,
                visit,
                arg,
                why,
                eb,
            )
        })
    }
}

/// # Safety
/// `gens` must be valid for `ngens` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_fold_idx_new(
    gens: *const u64,
    ngens: c_int,
    npages: c_int,
) -> *mut SiftRsFoldIdx {
    // SAFETY: allocates window memory context and registers Rust handle ownership.
    unsafe {
        let wcx = sift_pg_cd_fold_idx_alloc_cx();
        let x = sift_rs_fold_idx_new(gens, ngens, npages, wcx);
        sift_pg_cd_own(x.cast(), sift_rs_fold_idx_drop);
        x
    }
}

/// # Safety
/// `x` may be null or a valid `CSiftColDeltaFoldIdx *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_fold_idx_reset(x: *mut SiftRsFoldIdx) {
    if x.is_null() {
        return;
    }
    let mut wcx = ptr::null_mut();
    // SAFETY: resets window context and clears active window.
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
            sift_pg_cd_mcxt_reset(wcx);
        }
        sift_rs_fold_idx_win_set(x, false, 0, 0, 0, false, ptr::null_mut());
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_fold_idx_gran` C signature.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_delta_fold_idx_gran(
    x: *mut SiftRsFoldIdx,
    gen_id: c_int,
    granule_id: u32,
    page_fn: *mut c_void,
    page_ctx: *mut c_void,
    npages: c_int,
    nrecords: u32,
    tid_remap_only: bool,
) -> *const c_void {
    let mut win_hi = 0u32;
    let mut win_map = ptr::null_mut();
    // SAFETY: probes cached fold window or builds new window inside `wcx`.
    unsafe {
        let probe = sift_rs_fold_idx_win_probe(
            x,
            gen_id,
            granule_id,
            tid_remap_only,
            &mut win_hi,
            &mut win_map,
        );
        if probe == 2 {
            return ptr::null();
        }
        if probe == 1 {
            return sift_col_delta_gran_map(win_map.cast(), granule_id).cast();
        }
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
        let old = sift_pg_cd_mcxt_switch(wcx);
        let gm = rs_out(ptr::null_mut(), ptr::null(), |out, eb| {
            sift_rs_fold_idx_gran_build(
                x,
                gen_id,
                granule_id,
                win_hi,
                npages,
                nrecords,
                tid_remap_only,
                sift_pg_cd_fold_page_read_try,
                page_fn,
                page_ctx,
                sift_pg_cd_fold_collect_rec_try,
                out,
                eb,
            )
        });
        let _ = sift_pg_cd_mcxt_switch(old);
        gm.cast()
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_fold_idx_part_digest` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_fold_idx_part_digest(
    x: *mut SiftRsFoldIdx,
    gen_id: c_int,
    page_fn: *mut c_void,
    page_ctx: *mut c_void,
    npages: c_int,
    nrecords: u32,
) -> u64 {
    let mut digest = 0u64;
    let mut ngranules = 0u32;
    // SAFETY: sums granule digests across `0..ngranules`.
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
            let gm = sift_col_delta_fold_idx_gran(
                x, gen_id, g, page_fn, page_ctx, npages, nrecords, false,
            );
            digest = digest.wrapping_add(sift_rs_fold_idx_gran_digest(g, gm.cast()));
        }
    }
    digest
}

/// # Safety
/// Pointers must match `sift_col_delta_fold_idx_gran_state` C signature.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_delta_fold_idx_gran_state(
    x: *mut SiftRsFoldIdx,
    gen_id: c_int,
    granule_id: u32,
    page_fn: *mut c_void,
    page_ctx: *mut c_void,
    npages: c_int,
    nrecords: u32,
    delta_cut: *mut u64,
    hash_lo: *mut u64,
    hash_hi: *mut u64,
    cols_out: *mut *mut c_void,
    ncols_out: *mut u32,
) -> bool {
    // SAFETY: computes granule state from fold index granule map.
    unsafe {
        let gm = sift_col_delta_fold_idx_gran(
            x, gen_id, granule_id, page_fn, page_ctx, npages, nrecords, false,
        );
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
    // SAFETY: `arg` points to stack `ForeignVisitCtx`.
    unsafe {
        let vc = &*arg.cast::<ForeignVisitCtx>();
        let mut loc = RelFileLocator::default();
        let mut primary = false;
        let mut tx_xmin = 0u32;
        let mut tick = 0u64;
        sift_pg_cd_foreign_env(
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
            sift_pg_cd_xid_precedes,
        );
        sift_pg_cd_foreign_visit_hooks(page, from_used, vc.part_gen, vc.granule);
    }
    true
}

struct ForeignWriterEmit {
    t: *const CSiftColDeltaTarget,
    ops: *const c_void,
    w: *mut c_void,
}

unsafe extern "C" fn foreign_emit_writer_cb(ctx: *mut c_void, h: *const ForeignEntryHdr) -> bool {
    // SAFETY: `ctx` points to stack `ForeignWriterEmit`.
    unsafe {
        let e = &*ctx.cast::<ForeignWriterEmit>();
        sift_pg_cd_foreign_emit_one(e.t, e.ops, e.w, h)
    }
}

/// Rust implementation of `sift_col_delta_foreign_writers` writing into caller's `w_out`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_cd_foreign_writers_into(
    rel: *mut c_void,
    entry: *const c_void,
    anchor: *const CSiftColDeltaAnchor,
    t: *const CSiftColDeltaTarget,
    ops: *const c_void,
    appends: u64,
    w_out: *mut c_void,
) {
    let mut loc = RelFileLocator::default();
    let mut primary = false;
    let mut tx_xmin = 0u32;
    let mut tick = 0u64;
    let mut part_id = 0u64;
    let mut mblk = 0u32;
    let mut mgen = 0u64;
    let mut tblk = 0u32;
    let mut watch = CSiftColDeltaWatch::default();
    let mut need_meta = false;
    let mut sorted = 0;
    // SAFETY: drives foreign column-delta watch/follow/scan directly in Rust.
    unsafe {
        sift_pg_cd_foreign_env(rel, &mut loc, &mut primary, &mut tx_xmin, &mut tick);
        sift_pg_cd_entry_watch_fields(entry, &mut part_id, &mut mblk, &mut mgen, &mut tblk);
        let tr = &*t;
        sift_rs_foreign_prepare(
            &loc,
            part_id,
            tr.part_gen,
            tr.granule_id,
            tx_xmin,
            primary,
            appends,
            tick,
            sift_pg_cd_xid_precedes,
            (&raw mut watch).cast(),
            &mut need_meta,
            &mut sorted,
        );
        let changed = need_meta || !sift_col_delta_watch_matches(&watch, entry, anchor);
        if changed {
            let mut r = core::mem::MaybeUninit::<CSiftColDeltaWatchRead>::zeroed().assume_init();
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
            if !sift_col_delta_watch_read(
                rel,
                entry,
                anchor,
                ptr::null(),
                0,
                &watch,
                &prune,
                foreign_visit_page_cb as *const () as *mut c_void,
                (&raw mut vc).cast(),
                &mut r,
            ) {
                let had_watch = watch.npages > 0;
                sift_rs_foreign_reset_active((&raw mut watch).cast());
                sorted = 0;
                if !had_watch
                    || !sift_col_delta_watch_read(
                        rel,
                        entry,
                        anchor,
                        ptr::null(),
                        0,
                        &watch,
                        &prune,
                        foreign_visit_page_cb as *const () as *mut c_void,
                        (&raw mut vc).cast(),
                        &mut r,
                    )
                {
                    sift_pg_cd_corrupt_chain(rel, part_id);
                }
            }
            sift_col_delta_watch_set(&mut watch, anchor, &r);
            sift_col_delta_watch_release(&mut r);
        }
        sift_pg_cd_foreign_finish_commit(changed, &mut tick);
        sift_rs_foreign_finish(
            changed,
            sorted,
            (&raw const watch).cast(),
            appends,
            primary,
            tick,
        );
        let mut emit_ctx = ForeignWriterEmit { t, ops, w: w_out };
        sift_rs_foreign_scan_writers(tr.tid, foreign_emit_writer_cb, (&raw mut emit_ctx).cast());
    }
}
