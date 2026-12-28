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
use sift_abi::{HostF1Log, HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
pub(crate) unsafe fn sift_r3_trk_rechain_rel(relid: u32, eb: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let mut tbls = [0u32; 512];
        let lc = crate::pg_value!(pg::raw::maint_relation_get_index_list(
            false,
            core::ptr::null_mut(),
            u64::from(relid),
            tbls.as_mut_ptr().cast(),
            tbls.len() as i64,
            eb,
        ));
        let nt = lc as usize;
        for &tbl in &tbls[..nt] {
            let oc = crate::pg_value!(pg::raw::try_relation_open(
                u64::from(tbl),
                i64::from(ACCESS_SHARE_LOCK),
                eb
            ));
            let heap = oc;
            if heap.is_null() {
                continue;
            }
            let mut out_st = SiftStatus::Ok;
            if sift_cpg_rel_kind(heap.cast()) as u8 == b'r' {
                let mut idx_oids = [0u32; 256];
                let (st, ilc) = pg::raw::maint_relation_get_index_list(
                    true,
                    heap.cast(),
                    0,
                    idx_oids.as_mut_ptr().cast(),
                    idx_oids.len() as i64,
                    eb,
                );
                if st != SiftStatus::Ok {
                    out_st = st;
                } else {
                    for &ioid in &idx_oids[..(ilc as usize)] {
                        let mut idx = ptr::null_mut();
                        let st = sift_cpg_index_open(ioid, ROW_EXCLUSIVE_LOCK, &mut idx, eb);
                        if st != SiftStatus::Ok {
                            out_st = st;
                            break;
                        }
                        let qc = pg::index_state(idx.cast());
                        if qc.2 {
                            let (mut log, mut chan) = (ptr::null_mut(), SiftTombChanC::default());
                            let st = sift_r3_trk_log_get(idx, false, &mut log, &mut chan, eb);
                            if st != SiftStatus::Ok {
                                out_st = st;
                            } else {
                                let ctid = crate::track::sift_col_track_ctid(idx);
                                let mut trigs = ptr::null_mut();
                                let st = sift_rs_col_hear_find(idx, ctid, &mut trigs, eb);
                                if st != SiftStatus::Ok {
                                    out_st = st;
                                } else {
                                    let (mut w0, mut w1, mut ok0, mut ok1) =
                                        (0u32, 0u32, false, false);
                                    let _ = crate::guard::run_ffi(eb, || {
                                        sift_rs_col_hear_all_ok(trigs.cast(), 0, &mut w0, &mut ok0)
                                    });
                                    let _ = crate::guard::run_ffi(eb, || {
                                        sift_rs_col_hear_all_ok(trigs.cast(), 1, &mut w1, &mut ok1)
                                    });
                                    let vouched = !log.is_null()
                                        && chan.flags == SIFT_TOMB_CURRENT
                                        && ok0
                                        && ok1
                                        && w0 == chan.witness[0]
                                        && w1 == chan.witness[1];
                                    let mut plan = HearPlanC::default();
                                    let st = sift_rs_col_hear_plan(
                                        heap.cast(),
                                        idx,
                                        trigs,
                                        (&raw mut plan).cast(),
                                        eb,
                                    );
                                    if st != SiftStatus::Ok {
                                        out_st = st;
                                    } else {
                                        let mut why = ptr::null();
                                        let _ = sift_r3_trk_track_deaf(heap.cast(), &mut why, eb);
                                        let mut applied = false;
                                        let heard = why.is_null()
                                            && !plan.bad
                                            && sift_rs_col_hear_apply(
                                                heap.cast(),
                                                idx,
                                                (&raw const plan).cast(),
                                                &mut applied,
                                                eb,
                                            ) == SiftStatus::Ok
                                            && applied;
                                        if vouched {
                                            let mut nch = SiftTombChanC::default();
                                            if heard {
                                                let mut tr2 = ptr::null_mut();
                                                let _ =
                                                    sift_rs_col_hear_find(idx, ctid, &mut tr2, eb);
                                                nch = chan;
                                                let _ = crate::guard::run_ffi(eb, || {
                                                    sift_rs_col_hear_witness(
                                                        tr2.cast(),
                                                        0,
                                                        &mut nch.witness[0],
                                                    )
                                                });
                                                let _ = crate::guard::run_ffi(eb, || {
                                                    sift_rs_col_hear_witness(
                                                        tr2.cast(),
                                                        1,
                                                        &mut nch.witness[1],
                                                    )
                                                });
                                            }
                                            let st = sift_r3_trk_log_set_chan(idx, log, &nch, eb);
                                            if st != SiftStatus::Ok {
                                                out_st = st;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        sift_cpg_index_close(idx, 0);
                        if out_st != SiftStatus::Ok {
                            break;
                        }
                    }
                }
            }
            sift_cpg_rel_close(heap.cast(), 0);
            sift_pg_base::try_status!(out_st);
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_r3_trk_reconcile_remove(
    index: *mut HostRel,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut nblocks = 0u32;
        crate::try_status!(sift_cpg_rel_nblocks(index, &mut nblocks, eb));
        let (mut log, mut chan) = (ptr::null_mut(), SiftTombChanC::default());
        if nblocks != 0 {
            crate::try_status!(sift_r3_trk_log_get(index, false, &mut log, &mut chan, eb));
        }
        crate::try_status!(crate::guard::run_ffi(eb, || sift_rs_col_hear_remove(index)));
        if !log.is_null() && chan.flags != 0 {
            let zero = SiftTombChanC::default();
            return sift_r3_trk_log_set_chan(index, log, &zero, eb);
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_r3_trk_open_heap_briefly(
    index: *mut HostRel,
    lockmode: c_int,
    what: *const c_char,
) -> Result<*mut c_void, sift_host::SiftError> {
    let c = unsafe {
        pg::col_open_heap_briefly(index.cast(), i64::from(lockmode), what.cast_mut().cast())
    }?;
    Ok(core::ptr::with_exposed_provenance_mut(c as usize))
}
#[inline]
pub(crate) unsafe fn sift_r3_trk_table_close(
    rel: *mut HostRel,
    lockmode: c_int,
    _eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cpg_table_close(rel, lockmode) };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_trk_index_open(
    oid: u32,
    lockmode: c_int,
    out_idx: *mut *mut HostRel,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cpg_index_open(oid, lockmode, out_idx, eb) }
}
#[inline]
pub(crate) unsafe fn sift_r3_trk_index_close(
    rel: *mut HostRel,
    lockmode: c_int,
    _eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cpg_index_close(rel, lockmode) };
    SiftStatus::Ok
}
pub(crate) unsafe fn sift_r3_trk_hear_has_any(
    index: *mut HostRel,
    out_has: *mut bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut trigs = ptr::null_mut();
        let st = sift_rs_col_hear_find(index, false, &mut trigs, eb);
        if st == SiftStatus::Ok {
            *out_has = !trigs.is_null();
        }
        st
    }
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
    out_ok: *mut bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ends = false;
        let st = crate::root::am::sift_rs_col_ends_rows(heapoid, &mut ends, eb);
        sift_pg_base::try_status!(st);
        if ends {
            *out_ok = false;
            return SiftStatus::Ok;
        }
        let (st, c) =
            pg::raw::col_track_made_before(snap, own, u64::from(indexoid), u64::from(base_xid), eb);
        if st == SiftStatus::Ok {
            let mut ok = c != 0;
            if ok && !own {
                ok = sift_cpg_xid_state(base_xid) == 1;
            }
            *out_ok = ok;
        }
        st
    }
}
pub(crate) fn sift_r3_trk_test_hold_gate(gate_kind: c_int) -> Result<(), sift_host::SiftError> {
    unsafe { pg::track_gate(i64::from(gate_kind)) }
}
pub(crate) unsafe fn sift_r3_trk_check_err(
    heap: *mut HostRel,
    is_ctid: bool,
    why: *const c_char,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rname = CStr::from_ptr(sift_cpg_rel_name(heap)).to_string_lossy();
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
            eb,
        )
    }
}
pub(crate) unsafe fn sift_r3_dv_init(
    index: *mut HostRel,
    old_rel: *mut c_void,
    out: *mut DvCutInitC,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let mut xid = 0u32;
    crate::try_status!(unsafe { sift_cpg_cur_xid(&mut xid, eb) });
    let mut cid = 0u32;
    crate::try_status!(unsafe { sift_r3_trk_stmt_cid(&mut cid, eb) });
    let c = crate::pg_value!(unsafe { pg::raw::relation_info(index.cast(), old_rel.cast(), eb) });
    let wb = unsafe { sift_cpg_mem_budget(0, 1, 1) };
    let flush_at = ((wb / 4).min(4 * 1024 * 1024) / 8).max(64) as u32;
    let mut cut_leaf = c.0 as c_int;
    let cut_att = c.3 as i16;
    if cut_leaf >= 0 && cut_att == 0 {
        cut_leaf = -1;
    }
    unsafe {
        *out = DvCutInitC {
            flush_at,
            xid,
            cid,
            cut_leaf,
            cut_att,
            cut_name: c.2,
            _pad: 0,
            cut_def_ptr: c.1.cast(),
        };
    }
    SiftStatus::Ok
}
pub(crate) struct SiftR3DvSlotCutValArgs<'a0, 'a1> {
    pub(crate) slot: *mut sift_abi::HostSlot,
    pub(crate) upto: i16,
    pub(crate) cut_att: i16,
    pub(crate) cut_def: *const c_void,
    pub(crate) cut_name: bool,
    pub(crate) out_isnull: &'a0 mut bool,
    pub(crate) out_val: *mut i64,
    pub(crate) eb: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_dv_slot_cut_val(
    SiftR3DvSlotCutValArgs {
        slot,
        upto,
        cut_att,
        cut_def,
        cut_name,
        out_isnull,
        out_val,
        eb,
    }: SiftR3DvSlotCutValArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let (st, c) = pg::raw::slot_getsomeattrs(
            slot.cast(),
            i64::from(upto),
            i64::from(cut_att),
            cut_def.cast_mut().cast(),
            cut_name,
            eb,
        );
        if st == SiftStatus::Ok {
            *out_isnull = c.0;
            if !c.0 {
                *out_val = c.1;
            }
        }
        st
    }
}
pub(crate) struct SiftR3DvDirReadArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) index: *mut HostRel,
    pub(crate) cut_leaf: c_int,
    pub(crate) has_val: bool,
    pub(crate) has_null: bool,
    pub(crate) lo: i64,
    pub(crate) hi: i64,
    pub(crate) out_snap: &'a0 mut *mut c_void,
    pub(crate) out_partial: &'a1 mut bool,
    pub(crate) out_segs: &'a2 mut *mut TrackSegInfoC,
    pub(crate) out_nsegs: *mut c_int,
    pub(crate) eb: &'a3 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_dv_dir_read(
    SiftR3DvDirReadArgs {
        index,
        cut_leaf,
        has_val,
        has_null,
        lo,
        hi,
        out_snap,
        out_partial,
        out_segs,
        out_nsegs,
        eb,
    }: SiftR3DvDirReadArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let c = crate::pg_value!(pg::raw::col_key_range_by(
            i64::from(cut_leaf),
            has_val,
            has_null,
            lo,
            hi,
            index.cast(),
            eb,
        ));
        let snap = c;
        let mut nsegs = 0;
        let segs = sift_r3_dir_segs(snap.cast(), &mut nsegs);
        let partial = (*snap.cast::<CSiftDirSnapshot>()).partial;
        let mut arr = ptr::null_mut();
        if nsegs > 0 {
            let sz = (nsegs as usize) * core::mem::size_of::<TrackSegInfoC>();
            let st = sift_cpg_palloc(ptr::null_mut(), sz, false, &mut arr, eb);
            if st != SiftStatus::Ok {
                sift_cpg_dir_free(snap.cast());
                return st;
            }
            let dst = arr.cast::<TrackSegInfoC>();
            for (i, e) in opt_slice(segs, nsegs as usize).iter().enumerate() {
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
        *out_snap = snap.cast();
        *out_partial = partial;
        *out_segs = arr.cast();
        *out_nsegs = nsegs;
        SiftStatus::Ok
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
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::tomb_append_many(index.cast(), log, ents.cast_mut().cast(), i64::from(n)) }
}
pub(crate) unsafe fn sift_r3_dv_lock_tomb(
    index: *mut HostRel,
    lock: bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if lock {
            sift_cpg_lock_page(index, SIFT_TOMB_LOCK_BLKNO, SHARE_LOCK, eb)
        } else {
            sift_cpg_unlock_page(index, SIFT_TOMB_LOCK_BLKNO, SHARE_LOCK);
            SiftStatus::Ok
        }
    }
}
pub(crate) unsafe fn sift_r3_dv_stamp_format(
    index: *mut HostRel,
    log: *mut HostF1Log,
    fmt: u8,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (cxt, dir_slot) = {
            let p = log.cast::<*mut c_void>();
            (*p, *p.add(1))
        };
        crate::try_status!(crate::guard::run_ffi(eb, || {
            sift_rs_f1_dir_reload(index, dir_slot.cast(), cxt.cast())
        }));
        let cur_dir = { *dir_slot.cast::<*const c_void>() };
        let e = sift_cpg_tomb_find_seg(cur_dir.cast());
        if !e.is_null() && (*e).format < fmt {
            return pg::raw::tomb_set_format(index.cast(), u64::from(fmt), eb).0;
        }
        SiftStatus::Ok
    }
}
pub(crate) struct SiftR3DvEncodeIntoArgs<'a0, 'a1, 'a2> {
    pub(crate) slots_ptr: *mut *mut SiftTombC,
    pub(crate) nslots: &'a0 mut u32,
    pub(crate) capslots: &'a1 mut u32,
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) seg_gen: u64,
    pub(crate) unit: u32,
    pub(crate) xid: u32,
    pub(crate) cid: u32,
    pub(crate) rows: *const u32,
    pub(crate) nrows: u32,
    pub(crate) _eb: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_dv_encode_into(
    SiftR3DvEncodeIntoArgs {
        slots_ptr,
        nslots,
        capslots,
        mcxt,
        seg_gen,
        unit,
        xid,
        cid,
        rows,
        nrows,
        _eb,
    }: SiftR3DvEncodeIntoArgs<'_, '_, '_>,
) -> SiftStatus {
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
    SiftStatus::Ok
}
pub(crate) unsafe fn sift_r3_dv_addr_idx_make(
    keys: *const u64,
    n: u32,
    mcxt: *mut HostMemCtx,
) -> Result<*mut c_void, sift_host::SiftError> {
    let c =
        unsafe { pg::maint_memory_context_switch_to(mcxt, keys.cast_mut().cast(), u64::from(n)) }?;
    Ok(c)
}
pub(crate) unsafe fn sift_r3_dv_mem_begin(
    mt: &mut SiftMemTrackerC,
    mcxt: *mut HostMemCtx,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let budget = sift_cpg_mem_budget(0, 1, 1);
        sift_r3_mem_init_sub(mt, c"col_dead_keys".as_ptr(), mcxt, budget, eb)
    }
}
pub(crate) unsafe fn sift_r3_dv_mem_check(
    mt: &mut SiftMemTrackerC,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_mem_assert_within(mt, eb) }
}
pub(crate) unsafe fn sift_r3_dv_test_phase_wait(eb: &mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::delete_wait(eb) }.0
}
pub(crate) unsafe fn sift_r3_rows_register_hooks(eb: &mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::rowmemo_reset(eb).0 }
}
pub(crate) fn sift_r3_rows_test_no_track() -> bool {
    let c = unsafe { pg::rows_test_no_track() };
    c.1
}
pub(crate) fn sift_r3_rows_test_no_supersede() -> bool {
    let c = unsafe { pg::rows_test_no_track() };
    c.2
}
pub(crate) unsafe fn sift_r3_rows_trigger_index(
    tg_oid: u32,
    out_idx: &mut u32,
    out_h0: &mut u32,
    out_h1: &mut u32,
    out_live: *mut bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut idx = INVALID_OID;
        let st = sift_rs_col_track_trigger_index(tg_oid, &mut idx, eb);
        sift_pg_base::try_status!(st);
        let (st, c) = pg::raw::track_hash(u64::from(idx), eb);
        if st == SiftStatus::Ok {
            *out_idx = idx;
            *out_h0 = c.1 as u32;
            *out_h1 = c.2 as u32;
            *out_live = c.0 != 0;
        }
        st
    }
}
pub(crate) fn sift_r3_rows_orphan_fired() -> Result<(), sift_host::SiftError> {
    unsafe { crate::track::drop::sift_rs_col_track_orphan_fired() }
}
pub(crate) fn sift_r3_rows_index_live(indexoid: u32) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::col_track_index_live(u64::from(indexoid)) }?;
    Ok(c != 0)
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
) -> Result<(), sift_host::SiftError> {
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
) -> Result<bool, sift_host::SiftError> {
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
    out_rel: *mut *mut HostRel,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cpg_table_open(oid, lockmode, out_rel, eb) }
}
pub(crate) unsafe fn sift_r3_rows_trigger_protocol_err(eb: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        ereport_b2(
            PG_ERROR,
            ERRCODE_TRIGGER_PROTOCOL,
            "sift.col_track_old_rows is the trigger of an index option: AFTER UPDATE or DELETE, FOR EACH STATEMENT with an old table, or FOR EACH ROW",
            None,
            None,
            eb,
        )
    }
}
