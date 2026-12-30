use super::transaction_hooks::*;
use crate::abi::bm::SiftMemTrackerC;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_cur_xid, sift_cpg_dir_free, sift_cpg_index_close, sift_cpg_index_open,
    sift_cpg_lock_page, sift_cpg_mem_budget, sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_close,
    sift_cpg_rel_kind, sift_cpg_rel_name, sift_cpg_rel_nblocks, sift_cpg_table_close,
    sift_cpg_table_open, sift_cpg_tomb_find_seg, sift_cpg_unlock_page, sift_cpg_xid_state,
};
use crate::col::track::hear::{
    sift_rs_col_hear_all_ok, sift_rs_col_hear_find, sift_rs_col_hear_plan, sift_rs_col_hear_witness,
};
use crate::col::track::swap::{
    sift_rs_col_hear_apply, sift_rs_col_hear_remove, sift_rs_col_track_trigger_index,
};
use crate::common::host_out;
use crate::dml::tomb_dv::{SiftDvEncodeArgs, sift_dv_encode};
use crate::leaf::pg;
use crate::leaf::segment_callbacks::{
    sift_r3_dir_segs, sift_r3_mem_assert_within, sift_r3_mem_init_sub,
};
use crate::store::ops::CSiftDirSnapshot;
use crate::store::store::sift_rs_f1_dir_reload;
use crate::track::dv::DvCutInitC;
use crate::track::{INVALID_OID, SIFT_TOMB_CURRENT, SiftTombC, SiftTombChanC, TrackSegInfoC};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostF1Log, HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
pub(crate) unsafe fn sift_r3_trk_rechain_rel(relid: u32) -> Result<(), SiftError> {
    unsafe {
        let mut tbls = [0u32; 512];
        let lc = pg::run(|eb| {
            pg::raw::maint_relation_get_index_list(
                false,
                ptr::null_mut(),
                u64::from(relid),
                tbls.as_mut_ptr().cast(),
                tbls.len() as i64,
                eb,
            )
        })?;
        for &tbl in &tbls[..(lc as usize)] {
            let heap = pg::run(|eb| {
                pg::raw::try_relation_open(u64::from(tbl), i64::from(ACCESS_SHARE_LOCK), eb)
            })?;
            if heap.is_null() {
                continue;
            }
            let res = (|| -> Result<(), SiftError> {
                if sift_cpg_rel_kind(heap.cast()) as u8 != b'r' {
                    return Ok(());
                }
                let mut idx_oids = [0u32; 256];
                let ilc = pg::run(|eb| {
                    pg::raw::maint_relation_get_index_list(
                        true,
                        heap.cast(),
                        0,
                        idx_oids.as_mut_ptr().cast(),
                        idx_oids.len() as i64,
                        eb,
                    )
                })?;
                for &ioid in &idx_oids[..(ilc as usize)] {
                    let idx = host_out(ptr::null_mut(), |o, eb| {
                        sift_cpg_index_open(ioid, ROW_EXCLUSIVE_LOCK, o, eb)
                    })?;
                    let ires = (|| -> Result<(), SiftError> {
                        if !pg::index_state(idx.cast()).2 {
                            return Ok(());
                        }
                        let (log, chan) = sift_r3_trk_log_get(idx, false)?;
                        let ctid = crate::track::sift_col_track_ctid(idx);
                        let trigs = host_out(ptr::null_mut(), |o, eb| {
                            sift_rs_col_hear_find(idx, ctid, o, eb)
                        })?;
                        let (mut w0, mut w1, mut ok0, mut ok1) = (0u32, 0u32, false, false);
                        let _ = sift_rs_col_hear_all_ok(trigs.cast(), 0, &mut w0, &mut ok0);
                        let _ = sift_rs_col_hear_all_ok(trigs.cast(), 1, &mut w1, &mut ok1);
                        let vouched = !log.is_null()
                            && chan.flags == SIFT_TOMB_CURRENT
                            && ok0
                            && ok1
                            && w0 == chan.witness[0]
                            && w1 == chan.witness[1];
                        let mut plan = HearPlanC::default();
                        host_result!(sift_rs_col_hear_plan(
                            heap.cast(),
                            idx,
                            trigs,
                            (&raw mut plan).cast(),
                        ))?;
                        let why = sift_r3_trk_track_deaf(heap.cast()).unwrap_or(ptr::null());
                        let heard = why.is_null()
                            && !plan.bad
                            && host_out(false, |o, eb| {
                                sift_rs_col_hear_apply(
                                    heap.cast(),
                                    idx,
                                    (&raw const plan).cast(),
                                    o,
                                    eb,
                                )
                            })
                            .unwrap_or(false);
                        if vouched {
                            let mut nch = SiftTombChanC::default();
                            if heard {
                                if let Ok(tr2) = host_out(ptr::null_mut(), |o, eb| {
                                    sift_rs_col_hear_find(idx, ctid, o, eb)
                                }) {
                                    nch = chan;
                                    let _ = sift_rs_col_hear_witness(
                                        tr2.cast(),
                                        0,
                                        &mut nch.witness[0],
                                    );
                                    let _ = sift_rs_col_hear_witness(
                                        tr2.cast(),
                                        1,
                                        &mut nch.witness[1],
                                    );
                                }
                            }
                            sift_r3_trk_log_set_chan(idx, log, &nch)?;
                        }
                        Ok(())
                    })();
                    sift_cpg_index_close(idx, 0);
                    ires?;
                }
                Ok(())
            })();
            sift_cpg_rel_close(heap.cast(), 0);
            res?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_trk_reconcile_remove(index: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let nblocks = host_out(0u32, |o, eb| sift_cpg_rel_nblocks(index, o, eb))?;
        let (log, chan) = if nblocks != 0 {
            sift_r3_trk_log_get(index, false)?
        } else {
            (ptr::null_mut(), SiftTombChanC::default())
        };
        sift_rs_col_hear_remove(index)?;
        if !log.is_null() && chan.flags != 0 {
            let zero = SiftTombChanC::default();
            sift_r3_trk_log_set_chan(index, log, &zero)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_trk_open_heap_briefly(
    index: *mut HostRel,
    lockmode: c_int,
    what: *const c_char,
) -> Result<*mut c_void, SiftError> {
    let c = unsafe {
        pg::col_open_heap_briefly(index.cast(), i64::from(lockmode), what.cast_mut().cast())
    }?;
    Ok(ptr::with_exposed_provenance_mut(c as usize))
}
#[inline]
pub(crate) unsafe fn sift_r3_trk_table_close(rel: *mut HostRel, lockmode: c_int) {
    unsafe { sift_cpg_table_close(rel, lockmode) };
}
#[inline]
pub(crate) unsafe fn sift_r3_trk_index_open(
    oid: u32,
    lockmode: c_int,
) -> Result<*mut HostRel, SiftError> {
    host_out(ptr::null_mut(), |o, eb| unsafe {
        sift_cpg_index_open(oid, lockmode, o, eb)
    })
}
#[inline]
pub(crate) unsafe fn sift_r3_trk_index_close(rel: *mut HostRel, lockmode: c_int) {
    unsafe { sift_cpg_index_close(rel, lockmode) };
}
pub(crate) unsafe fn sift_r3_trk_hear_has_any(index: *mut HostRel) -> Result<bool, SiftError> {
    let trigs = host_out(ptr::null_mut(), |o, eb| unsafe {
        sift_rs_col_hear_find(index, false, o, eb)
    })?;
    Ok(!trigs.is_null())
}
#[inline]
pub(crate) unsafe fn sift_r3_trk_catmemo_begin(_ring: *mut c_void) -> u64 {
    unsafe { pg::catmemo_begin() }
}
#[inline]
pub(crate) unsafe fn sift_r3_trk_catmemo_valid(_ring: *mut c_void, memo_gen: u64) -> bool {
    unsafe { pg::catmemo_valid(memo_gen) != 0 }
}
#[inline]
pub(crate) unsafe fn sift_r3_trk_catmemo_slot(_ring: *mut c_void, _n: c_int) -> c_int {
    unsafe { pg::catmemo_slot() as c_int }
}
pub(crate) unsafe fn sift_r3_trk_snap_check(
    indexoid: u32,
    heapoid: u32,
    snap: *mut sift_abi::HostSnap,
    base_xid: u32,
    own: bool,
) -> Result<bool, SiftError> {
    unsafe {
        if host_out(false, |o, eb| {
            crate::root::am::sift_rs_col_ends_rows(heapoid, o, eb)
        })? {
            return Ok(false);
        }
        let c = pg::run(|eb| {
            pg::raw::col_track_made_before(snap, own, u64::from(indexoid), u64::from(base_xid), eb)
        })?;
        Ok(c != 0 && (own || sift_cpg_xid_state(base_xid) == 1))
    }
}
pub(crate) fn sift_r3_trk_test_hold_gate(gate_kind: c_int) -> Result<(), SiftError> {
    unsafe { pg::track_gate(i64::from(gate_kind)) }
}
pub(crate) unsafe fn sift_r3_trk_check_err(
    heap: *mut HostRel,
    is_ctid: bool,
    why: *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        let rname = sift_pg_base::cstr::cstr_lossy(sift_cpg_rel_name(heap));
        let msg = if is_ctid {
            format!("track_changes: table \"{rname}\" is not a heap table")
        } else {
            format!("track_changes: table \"{rname}\" cannot be tracked")
        };
        let detail = if is_ctid {
            "track_changes = 'ctid' tombstones the heap address of a row version.".to_string()
        } else {
            let w = if why.is_null() {
                ""
            } else {
                CStr::from_ptr(why).to_str().unwrap_or("")
            };
            format!("{w}.")
        };
        ereport_b2(
            PG_ERROR,
            ERRCODE_FEATURE_NOT_SUPPORTED,
            &msg,
            Some(&detail),
            Some(
                "WITH (track_changes = 'off') builds the index without it: reads of the index check the heap.",
            ),
        )
    }
}
pub(crate) unsafe fn sift_r3_dv_init(
    index: *mut HostRel,
    old_rel: *mut c_void,
) -> Result<DvCutInitC, SiftError> {
    unsafe {
        let xid = host_out(0u32, |o, eb| sift_cpg_cur_xid(o, eb))?;
        let cid = sift_r3_trk_stmt_cid()?;
        let c = pg::run(|eb| pg::raw::relation_info(index.cast(), old_rel.cast(), eb))?;
        let wb = sift_cpg_mem_budget(0, 1, 1);
        let flush_at = ((wb / 4).min(4 * 1024 * 1024) / 8).max(64) as u32;
        let mut cut_leaf = c.0 as c_int;
        let cut_att = c.3 as i16;
        if cut_leaf >= 0 && cut_att == 0 {
            cut_leaf = -1;
        }
        Ok(DvCutInitC {
            flush_at,
            xid,
            cid,
            cut_leaf,
            cut_att,
            cut_name: c.2,
            _pad: 0,
            cut_def_ptr: c.1.cast(),
        })
    }
}
pub(crate) unsafe fn sift_r3_dv_slot_cut_val(
    slot: *mut sift_abi::HostSlot,
    upto: i16,
    cut_att: i16,
    cut_def: *const c_void,
    cut_name: bool,
) -> Result<Option<i64>, SiftError> {
    let c = unsafe {
        pg::run(|eb| {
            pg::raw::slot_getsomeattrs(
                slot.cast(),
                i64::from(upto),
                i64::from(cut_att),
                cut_def.cast_mut().cast(),
                cut_name,
                eb,
            )
        })?
    };
    Ok((!c.0).then_some(c.1))
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_dv_dir_read(
    index: *mut HostRel,
    cut_leaf: c_int,
    has_val: bool,
    has_null: bool,
    lo: i64,
    hi: i64,
) -> Result<(*mut c_void, bool, *mut TrackSegInfoC, usize), SiftError> {
    unsafe {
        let snap = pg::run(|eb| {
            pg::raw::col_key_range_by(
                i64::from(cut_leaf),
                has_val,
                has_null,
                lo,
                hi,
                index.cast(),
                eb,
            )
        })?;
        let mut nsegs = 0;
        let segs = sift_r3_dir_segs(snap.cast(), &mut nsegs);
        let partial = (*snap.cast::<CSiftDirSnapshot>()).partial;
        let mut arr = ptr::null_mut();
        if nsegs > 0 {
            let sz = (nsegs as usize) * core::mem::size_of::<TrackSegInfoC>();
            arr = match host_out(ptr::null_mut(), |o, eb| {
                sift_cpg_palloc(ptr::null_mut(), sz, false, o, eb)
            }) {
                Ok(p) => p,
                Err(e) => {
                    sift_cpg_dir_free(snap.cast());
                    return Err(e);
                }
            };
            let dst = arr.cast::<TrackSegInfoC>();
            for (i, e) in opt_slice(segs, nsegs.max(0) as usize).iter().enumerate() {
                *dst.add(i) = TrackSegInfoC {
                    seg_gen: e.seg_gen,
                    ndocs: e.ndocs,
                    kind: e.kind,
                    format: e.format,
                    flags: e.flags,
                    has_xstamp: false,
                    _pad0: [0; 3],
                    xstamp: 0,
                    _pad1: 0,
                    entry_ptr: (e as *const SiftSegEntry).cast(),
                };
            }
        }
        Ok((snap.cast(), partial, arr.cast(), nsegs.max(0) as usize))
    }
}
pub(crate) unsafe fn sift_r3_dv_dir_free(
    snap: *mut sift_abi::handles::SiftDirSnapshot,
    segs: *mut TrackSegInfoC,
) {
    if !segs.is_null() {
        unsafe { sift_cpg_pfree(segs.cast()) };
    }
    if !snap.is_null() {
        unsafe { sift_cpg_dir_free(snap) };
    }
}
pub(crate) unsafe fn sift_r3_dv_append_many(
    index: *mut HostRel,
    log: *mut HostF1Log,
    ents: *const SiftTombC,
    n: c_int,
) -> Result<(), SiftError> {
    unsafe { pg::tomb_append_many(index.cast(), log, ents.cast_mut().cast(), i64::from(n)) }
}
pub(crate) unsafe fn sift_r3_dv_lock_tomb(
    index: *mut HostRel,
    lock: bool,
) -> Result<(), SiftError> {
    unsafe {
        if lock {
            host_result!(sift_cpg_lock_page(index, SIFT_TOMB_LOCK_BLKNO, SHARE_LOCK))
        } else {
            sift_cpg_unlock_page(index, SIFT_TOMB_LOCK_BLKNO, SHARE_LOCK);
            Ok(())
        }
    }
}
pub(crate) unsafe fn sift_r3_dv_stamp_format(
    index: *mut HostRel,
    log: *mut HostF1Log,
    fmt: u8,
) -> Result<(), SiftError> {
    unsafe {
        let p = log.cast::<*mut c_void>();
        let (cxt, dir_slot) = (*p, *p.add(1));
        sift_rs_f1_dir_reload(index, dir_slot.cast(), cxt.cast())?;
        let cur_dir = *dir_slot.cast::<*const c_void>();
        let e = sift_cpg_tomb_find_seg(cur_dir.cast());
        if !e.is_null() && (*e).format < fmt {
            pg::run(|eb| pg::raw::tomb_set_format(index.cast(), u64::from(fmt), eb))?;
        }
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_dv_encode_into(
    slots_ptr: *mut *mut SiftTombC,
    nslots: &mut u32,
    capslots: &mut u32,
    mcxt: *mut HostMemCtx,
    seg_gen: u64,
    unit: u32,
    xid: u32,
    cid: u32,
    rows: *const u32,
    nrows: u32,
) {
    unsafe {
        let _ = sift_dv_encode(SiftDvEncodeArgs {
            out: slots_ptr.cast(),
            nout: nslots,
            cap: capslots,
            cxt: mcxt,
            generation: seg_gen,
            part: unit,
            xid,
            cid,
            rows: opt_slice(rows, nrows as usize),
            n: nrows,
        });
    }
}
pub(crate) unsafe fn sift_r3_dv_addr_idx_make(
    keys: *const u64,
    n: u32,
    mcxt: *mut HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    unsafe { pg::maint_memory_context_switch_to(mcxt, keys.cast_mut().cast(), u64::from(n)) }
}
pub(crate) unsafe fn sift_r3_dv_mem_begin(
    mcxt: *mut HostMemCtx,
) -> Result<SiftMemTrackerC, SiftError> {
    host_out(SiftMemTrackerC::default(), |o, eb| unsafe {
        let budget = sift_cpg_mem_budget(0, 1, 1);
        sift_r3_mem_init_sub(o, c"col_dead_keys".as_ptr(), mcxt, budget, eb)
    })
}
pub(crate) unsafe fn sift_r3_dv_mem_check(mt: &mut SiftMemTrackerC) -> Result<(), SiftError> {
    unsafe { host_result!(sift_r3_mem_assert_within(mt)) }
}
pub(crate) unsafe fn sift_r3_dv_test_phase_wait() -> Result<(), SiftError> {
    unsafe { pg::run(|eb| pg::raw::delete_wait(eb)) }
}
pub(crate) unsafe fn sift_r3_rows_register_hooks() -> Result<(), SiftError> {
    unsafe { pg::run(|eb| pg::raw::rowmemo_reset(eb)) }
}
pub(crate) fn sift_r3_rows_test_no_track() -> bool {
    unsafe { pg::rows_test_no_track() }.1
}
pub(crate) fn sift_r3_rows_test_no_supersede() -> bool {
    unsafe { pg::rows_test_no_track() }.2
}
pub(crate) unsafe fn sift_r3_rows_trigger_index(
    tg_oid: u32,
) -> Result<(u32, [u32; 2], bool), SiftError> {
    unsafe {
        let idx = host_out(INVALID_OID, |o, eb| {
            sift_rs_col_track_trigger_index(tg_oid, o, eb)
        })?;
        let c = pg::run(|eb| pg::raw::track_hash(u64::from(idx), eb))?;
        Ok((idx, [c.1 as u32, c.2 as u32], c.0 != 0))
    }
}
pub(crate) fn sift_r3_rows_orphan_fired() -> Result<(), SiftError> {
    unsafe { crate::track::drop::sift_rs_col_track_orphan_fired() }
}
pub(crate) fn sift_r3_rows_index_live(indexoid: u32) -> Result<bool, SiftError> {
    Ok(unsafe { pg::col_track_index_live(u64::from(indexoid))? } != 0)
}
pub(crate) unsafe fn sift_r3_rows_quarantine_skips(index: *mut HostRel) -> bool {
    unsafe { pg::quarantine_skips(index.cast()) != 0 }
}
pub(crate) unsafe fn sift_r3_rows_finish_row_trigger(
    index: *mut HostRel,
    tg_rel: *mut c_void,
    tg_tuple: *mut c_void,
    hot: bool,
    trig_is_heap_only: bool,
    blk: u32,
    off: u16,
) -> Result<(), SiftError> {
    unsafe {
        pg::item_pointer_set(
            index.cast(),
            tg_rel.cast(),
            hot,
            u64::from(blk),
            u64::from(off),
            trig_is_heap_only,
            tg_tuple.cast(),
        )
    }
    .map(|_| ())
}
pub(crate) unsafe fn sift_r3_rows_stmt_superseded(
    index: *mut HostRel,
    heap: *mut HostRel,
    old_rel: *mut c_void,
    updatedcols: *mut c_void,
    fired_by_update: bool,
) -> Result<bool, SiftError> {
    let c = unsafe {
        pg::col_row_key_attno(
            index.cast(),
            heap.cast(),
            old_rel.cast(),
            updatedcols.cast(),
            fired_by_update,
        )
    }?;
    Ok(c != 0)
}
#[inline]
pub(crate) unsafe fn sift_r3_rows_table_open(
    oid: u32,
    lockmode: c_int,
) -> Result<*mut HostRel, SiftError> {
    host_out(ptr::null_mut(), |o, eb| unsafe {
        sift_cpg_table_open(oid, lockmode, o, eb)
    })
}
pub(crate) unsafe fn sift_r3_rows_trigger_protocol_err() -> Result<(), SiftError> {
    unsafe {
        ereport_b2(
            PG_ERROR,
            ERRCODE_TRIGGER_PROTOCOL,
            "sift.col_track_old_rows is the trigger of an index option: AFTER UPDATE or DELETE, FOR EACH STATEMENT with an old table, or FOR EACH ROW",
            None,
            None,
        )
    }
}
