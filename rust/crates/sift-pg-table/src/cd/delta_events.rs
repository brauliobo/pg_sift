use crate::cd::api_io::CSiftColDeltaDiskReader;
use crate::cd::dir_cov_pg::{CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftColDeltaPrune};
use crate::cd::epq::{CSiftColDeltaLast, sift_epq_ack_drop_unscoped, sift_rs_epq_ack_record};
use crate::cd::foreign::{
    SiftRsForeignPrepareArgs, sift_rs_foreign_begin_follow, sift_rs_foreign_finish, sift_rs_foreign_prepare,
    sift_rs_foreign_reset_active, sift_rs_foreign_scan_writers, sift_rs_foreign_visit_page_recs,
};
use crate::cd::mapcache::CSiftColDeltaWatch;
use crate::cd::point::CSiftColDeltaTarget;
use crate::cd::watch::{
    CSiftColDeltaWatchRead, PgWalkReverseHost, WatchReadRunReq, sift_rs_col_delta_watch_set, sift_rs_watch_read_run,
    to_walk_anchor, watch_matches,
};
use crate::cd::xlog::CSiftColDeltaAnchor;

use crate::leaf::cd_exec::sift_col_delta_disk_reader;
use crate::leaf::cd_fold::{
    cd_corrupt_chain, cd_entry_watch_fields, cd_epq_arm_xact, cd_foreign_emit_one, cd_foreign_env,
    cd_foreign_finish_commit, cd_foreign_visit_hooks, cd_rel_loc, cd_snap_mvcc_cid,
};
use crate::leaf::cd_fold::{
    cd_walk_rev_read_try as sift_pg_cd_walk_rev_read_try, cd_walk_rev_visit_try as sift_pg_cd_walk_rev_visit_try,
    cd_watch_visit_try as sift_pg_cd_watch_visit_try,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_pg_base::pg::frame::global as pg_global;
use sift_shm::RelFileLocator;
use sift_table_f2::col_delta::watch::WatchFields;
use sift_table_f2::col_delta::watch_exec::run_walk_reverse;
/* =========================================================================
 * 3. EPQ, Watch, Walk-Reverse, FoldIdx, Foreign direct C-ABI exports
 * ========================================================================= */
pub fn sift_epq_ack_record(loc: RelFileLocator, tid: u64, cid: u32, seen: CSiftColDeltaLast) {
    cd_epq_arm_xact();
    let _ = sift_rs_epq_ack_record(loc, tid, cid, seen);
}
pub unsafe fn sift_epq_ack_on_mvcc_fetch(rel: &sift_abi::HostRel, snap: *mut sift_abi::HostSnap, tid: u64) {
    unsafe {
        if let Some(cid) = snap.as_ref().and_then(cd_snap_mvcc_cid) {
            let loc = cd_rel_loc(rel);
            sift_epq_ack_drop_unscoped(&loc, tid, cid);
        }
    }
}
pub fn sift_col_delta_watch_matches(
    w: &CSiftColDeltaWatch,
    entry: &crate::types::CSiftPartitionEntry,
    a: &CSiftColDeltaAnchor,
) -> bool {
    let (mut pid, mut mblk, mut mgen, mut tblk) = (0u64, 0u32, 0u64, 0u32);

    cd_entry_watch_fields(entry, &mut pid, &mut mblk, &mut mgen, &mut tblk);
    let now = WatchFields {
        npages: c_int::from((*a).npages),
        manifest_blk: mblk,
        manifest_gen: mgen,
        tail_blk: tblk,
        delta_head_blkno: (*a).delta_head_blkno,
    };
    watch_matches(w, now)
}
pub unsafe fn sift_col_delta_watch_read(
    rel: &sift_abi::HostRel,
    entry: &crate::types::CSiftPartitionEntry,
    chain: (&CSiftColDeltaAnchor, Option<&[CSiftColDeltaDirEntry]>),
    watch: (u64, &CSiftColDeltaWatch),
    prune: Option<&CSiftColDeltaPrune>,
    visit: impl FnMut(u32, &[u8], u32) -> Result<bool, sift_host::SiftError>,
) -> Option<CSiftColDeltaWatchRead> {
    let (a, entries) = chain;
    let (manifest_ver, w) = watch;
    let (mut pid, mut mblk, mut mgen, mut tblk) = (0u64, 0u32, 0u64, 0u32);
    unsafe {
        cd_entry_watch_fields(entry, &mut pid, &mut mblk, &mut mgen, &mut tblk);
        let mut d = CSiftColDeltaDiskReader {
            rel: rel.as_ptr(),
            part_id: pid as u32,
            snap_manifest_ver: manifest_ver,
            head_mask: ptr::null_mut(),
        };
        let reader = sift_col_delta_disk_reader(&mut d);
        crate::common::tbl_pg_val(rel.as_ptr(), || {
            sift_rs_watch_read_run(
                WatchReadRunReq {
                    manifest_blk: mblk,
                    manifest_gen: mgen,
                    tail_blk: tblk,
                    anchor: a,
                    entries,
                    w: *w,
                    prune,
                    reader: &reader,
                },
                visit,
            )
        })
    }
}
pub unsafe fn sift_col_delta_walk_reverse(
    anchor: *const CSiftColDeltaAnchor,
    reader: *const CSiftColDeltaPageReader,
    visit: *mut c_void,
    arg: *mut c_void,
) -> *const c_char {
    unsafe {
        pg_global::result_out(ptr::null(), |why| {
            let mut host = PgWalkReverseHost {
                reader,
                read_try: sift_pg_cd_walk_rev_read_try,
                visit_try: sift_pg_cd_walk_rev_visit_try,
                visit_fn: visit,
                visit_arg: arg,
            };
            *why = run_walk_reverse(&mut host, to_walk_anchor(&*anchor))?.map_or(ptr::null(), core::ffi::CStr::as_ptr);
            Ok(())
        })
    }
}
struct ForeignVisitCtx {
    part_gen: u64,
    granule: u32,
}
unsafe extern "C" fn foreign_visit_page_cb(arg: *mut c_void, _blk: u32, page: *const c_char, from_used: u32) -> bool {
    unsafe {
        let vc = &*arg.cast::<ForeignVisitCtx>();
        let mut loc = RelFileLocator::default();
        let (mut primary, mut tx_xmin, mut tick) = (false, 0u32, 0u64);
        cd_foreign_env(None, &mut loc, &mut primary, &mut tx_xmin, &mut tick);
        sift_rs_foreign_visit_page_recs(page, from_used, vc.part_gen, vc.granule, tx_xmin);
        cd_foreign_visit_hooks();
    }
    true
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
        cd_foreign_env(Some(&*rel), &mut loc, &mut primary, &mut tx_xmin, &mut tick);
        cd_entry_watch_fields(&*entry.cast(), &mut part_id, &mut mblk, &mut mgen, &mut tblk);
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
            watch_out: Some(&mut watch),
            need_follow_out: &mut need_meta,
            sorted_out: &mut sorted,
        });
        let changed = need_meta || !sift_col_delta_watch_matches(&watch, &*entry.cast(), &*anchor);
        if changed {
            let prune = CSiftColDeltaPrune {
                part_gen: tr.part_gen,
                granule_lo: tr.granule_id,
                granule_hi: tr.granule_id,
                by_granule: true,
                attnum_bloom: 0,
            };
            let mut vc = ForeignVisitCtx { part_gen: tr.part_gen, granule: tr.granule_id };
            sift_rs_foreign_begin_follow();
            let mut read_watch = |w: &CSiftColDeltaWatch| {
                sift_col_delta_watch_read(
                    &*rel,
                    &*entry.cast(),
                    (&*anchor, None),
                    (0, w),
                    Some(&prune),
                    |blk, page, used| {
                        sift_pg_cd_watch_visit_try(
                            foreign_visit_page_cb as *mut c_void,
                            ptr::from_mut(&mut vc).cast(),
                            blk,
                            page.as_ptr().cast(),
                            used,
                        )
                    },
                )
            };
            let r = read_watch(&watch).unwrap_or_else(|| {
                let had_watch = watch.npages > 0;
                sift_rs_foreign_reset_active(Some(&mut watch));
                sorted = 0;
                if !had_watch {
                    cd_corrupt_chain(&*rel, part_id);
                }
                read_watch(&watch).unwrap_or_else(|| cd_corrupt_chain(&*rel, part_id))
            });
            sift_rs_col_delta_watch_set(&mut watch, c_int::from((*anchor).npages), &r);
        }
        cd_foreign_finish_commit(changed, &mut tick);
        sift_rs_foreign_finish(changed, sorted, Some(&watch), appends, primary, tick);
        sift_rs_foreign_scan_writers(tr.tid, |h| cd_foreign_emit_one(tr, &*ops.cast(), &mut *w_out.cast(), h));
    }
}
