use super::transaction_hooks::*;
use crate::abi::bm::SiftMemTrackerC;
use crate::col::pg_prim::{
    sift_cpg_cur_xid, sift_cpg_dir_free, sift_cpg_index_close, sift_cpg_index_open, sift_cpg_lock_page,
    sift_cpg_mem_budget, sift_cpg_rel_close, sift_cpg_rel_kind, sift_cpg_rel_name, sift_cpg_rel_nblocks,
    sift_cpg_table_close, sift_cpg_table_open, sift_cpg_tomb_find_seg, sift_cpg_unlock_page, sift_cpg_xid_state,
};
use crate::col::track::hear::{
    sift_rs_col_hear_all_ok, sift_rs_col_hear_find, sift_rs_col_hear_plan, sift_rs_col_hear_witness,
};
use crate::col::track::swap::{sift_rs_col_hear_apply, sift_rs_col_hear_remove, sift_rs_col_track_trigger_index};
use crate::common::host_out;
use crate::dml::tomb_dv::{SiftDvEncodeArgs, sift_dv_encode};
use crate::leaf::pg;
use crate::leaf::segment_callbacks::{sift_r3_dir_segs, sift_r3_mem_assert_within, sift_r3_mem_init_sub};
use crate::store::ops::CSiftDirSnapshot;
use crate::store::store::sift_rs_f1_dir_reload;
use crate::track::{INVALID_OID, SIFT_TOMB_CURRENT, SiftTombC, SiftTombChanC, TrackSegInfoC};
use core::ffi::{CStr, c_int, c_void};
use core::ptr::{self, NonNull};
use sift_abi::handles::SiftDirSnapshot;
use sift_abi::{HostF1Log, HostRel, HostSlot, HostSnap, PgBitmapset};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::McxtRef;
use sift_pg_sys::pg::HeapTupleData;

#[derive(Copy, Clone, Debug)]
pub(super) struct DvCutInitC {
    pub(super) flush_at: u32,
    pub(super) xid: u32,
    pub(super) cid: u32,
    pub(super) cut_leaf: c_int,
    pub(super) cut_att: i16,
    pub(super) cut_name: bool,
    cut_def_ptr: *const c_void,
}
impl DvCutInitC {
    pub(super) fn cut_def_ptr(&self) -> *const c_void {
        self.cut_def_ptr
    }
}

/// Owned directory snapshot paired with its decoded `TrackSegInfoC` metadata.
pub(super) struct TrackDirSnap {
    snap: *mut SiftDirSnapshot,
    pub(super) partial: bool,
    pub(super) segs: Vec<TrackSegInfoC>,
}
impl Drop for TrackDirSnap {
    fn drop(&mut self) {
        if !self.snap.is_null() {
            unsafe { sift_cpg_dir_free(self.snap) };
        }
    }
}

/// RAII share-lock guard on the tombstone lock page.
pub(super) struct TombLockGuard<'a>(&'a HostRel);
impl Drop for TombLockGuard<'_> {
    fn drop(&mut self) {
        unsafe { sift_cpg_unlock_page(self.0.as_ptr(), SIFT_TOMB_LOCK_BLKNO, SHARE_LOCK) };
    }
}

/// RAII open-index guard.
pub(super) struct OpenIndexGuard(NonNull<HostRel>, c_int);
impl OpenIndexGuard {
    pub(super) fn rel(&self) -> &HostRel {
        unsafe { self.0.as_ref() }
    }
}
impl Drop for OpenIndexGuard {
    fn drop(&mut self) {
        unsafe { sift_cpg_index_close(self.0.as_ptr(), self.1) };
    }
}

/// RAII open-table guard.
pub(super) struct OpenTableGuard(NonNull<HostRel>, c_int);
impl OpenTableGuard {
    pub(super) fn rel(&self) -> &HostRel {
        unsafe { self.0.as_ref() }
    }
}
impl Drop for OpenTableGuard {
    fn drop(&mut self) {
        unsafe { sift_cpg_table_close(self.0.as_ptr(), self.1) };
    }
}

pub(super) fn trk_rechain_rel(relid: u32) -> Result<(), SiftError> {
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
            let heap = pg::run(|eb| pg::raw::try_relation_open(u64::from(tbl), i64::from(ACCESS_SHARE_LOCK), eb))?;
            let Some(heap_r) = heap.cast::<HostRel>().as_ref() else {
                continue;
            };
            let res = (|| -> Result<(), SiftError> {
                if sift_cpg_rel_kind(heap_r.as_ptr()) as u8 != b'r' {
                    return Ok(());
                }
                let mut idx_oids = [0u32; 256];
                let ilc = pg::run(|eb| {
                    pg::raw::maint_relation_get_index_list(
                        true,
                        heap_r.as_ptr().cast(),
                        0,
                        idx_oids.as_mut_ptr().cast(),
                        idx_oids.len() as i64,
                        eb,
                    )
                })?;
                for &ioid in &idx_oids[..(ilc as usize)] {
                    let idx_g = trk_index_open(ioid, ROW_EXCLUSIVE_LOCK)?;
                    let idx_r = idx_g.rel();
                    if !pg::index_state(idx_r.as_ptr().cast()).2 {
                        continue;
                    }
                    let log_opt = trk_log_get(idx_r, false)?;
                    let ctid = crate::track::sift_col_track_ctid(idx_r.as_ptr());
                    let trigs = host_out(ptr::null_mut(), |o, eb| sift_rs_col_hear_find(idx_r, ctid, o, eb))?;
                    let (mut w0, mut w1, mut ok0, mut ok1) = (0u32, 0u32, false, false);
                    let _ = sift_rs_col_hear_all_ok(trigs.cast(), 0, &mut w0, &mut ok0);
                    let _ = sift_rs_col_hear_all_ok(trigs.cast(), 1, &mut w1, &mut ok1);
                    let vouched = log_opt.is_some_and(|(_, chan)| {
                        chan.flags == SIFT_TOMB_CURRENT && ok0 && ok1 && w0 == chan.witness[0] && w1 == chan.witness[1]
                    });
                    let mut plan = HearPlanC::default();
                    host_result!(sift_rs_col_hear_plan(heap_r, idx_r, trigs, (&raw mut plan).cast()))?;
                    let why = trk_track_deaf(heap_r)?;
                    let heard = why.is_null()
                        && !plan.bad
                        && host_out(false, |o, eb| {
                            sift_rs_col_hear_apply(heap_r, idx_r, (&raw const plan).cast(), o, eb)
                        })?;
                    if vouched && let Some((log_p, chan)) = log_opt {
                        let mut nch = SiftTombChanC::default();
                        if heard
                            && let Ok(tr2) =
                                host_out(ptr::null_mut(), |o, eb| sift_rs_col_hear_find(idx_r, ctid, o, eb))
                        {
                            nch = chan;
                            let _ = sift_rs_col_hear_witness(tr2.cast(), 0, &mut nch.witness[0]);
                            let _ = sift_rs_col_hear_witness(tr2.cast(), 1, &mut nch.witness[1]);
                        }
                        trk_log_set_chan(idx_r, &*log_p, &nch)?;
                    }
                }
                Ok(())
            })();
            sift_cpg_rel_close(heap_r.as_ptr(), 0);
            res?;
        }
        Ok(())
    }
}

pub(super) fn trk_reconcile_remove(index: &HostRel) -> Result<(), SiftError> {
    let nblocks = host_out(0u32, |o, eb| unsafe { sift_cpg_rel_nblocks(index.as_ptr(), o, eb) })?;
    let log_opt = if nblocks != 0 { trk_log_get(index, false)? } else { None };
    unsafe { sift_rs_col_hear_remove(index)? };
    if let Some((log_p, chan)) = log_opt
        && chan.flags != 0
    {
        let zero = SiftTombChanC::default();
        trk_log_set_chan(index, unsafe { &*log_p }, &zero)?;
    }
    Ok(())
}

pub(super) fn trk_open_heap_briefly(
    index: &HostRel,
    open_lock: c_int,
    close_lock: c_int,
    what: &'static CStr,
) -> Result<OpenTableGuard, SiftError> {
    let c = unsafe { pg::col_open_heap_briefly(index.as_ptr().cast(), i64::from(open_lock), what.as_ptr().cast())? };
    let ptr = NonNull::new(ptr::with_exposed_provenance_mut::<HostRel>(c as usize))
        .ok_or_else(|| SiftError::invariant("null brief heap"))?;
    Ok(OpenTableGuard(ptr, close_lock))
}

#[inline]
pub(super) fn trk_index_open(oid: u32, lockmode: c_int) -> Result<OpenIndexGuard, SiftError> {
    let p = host_out(ptr::null_mut(), |o, eb| unsafe { sift_cpg_index_open(oid, lockmode, o, eb) })?;
    let nn = NonNull::new(p).ok_or_else(|| SiftError::invariant("null opened index"))?;
    Ok(OpenIndexGuard(nn, 0))
}

pub(super) fn trk_hear_has_any(index: &HostRel) -> Result<bool, SiftError> {
    let trigs = host_out(ptr::null_mut(), |o, eb| unsafe { sift_rs_col_hear_find(index, false, o, eb) })?;
    Ok(!trigs.is_null())
}

#[inline]
pub(super) fn trk_catmemo_begin() -> u64 {
    unsafe { pg::catmemo_begin() }
}
#[inline]
pub(super) fn trk_catmemo_valid(memo_gen: u64) -> bool {
    unsafe { pg::catmemo_valid(memo_gen) != 0 }
}
#[inline]
pub(super) fn trk_catmemo_slot() -> usize {
    unsafe { pg::catmemo_slot() as usize }
}

pub(super) fn trk_snap_check(
    indexoid: u32,
    heapoid: u32,
    snap: &HostSnap,
    base_xid: u32,
    own: bool,
) -> Result<bool, SiftError> {
    unsafe {
        if host_out(false, |o, eb| crate::root::am::sift_rs_col_ends_rows(heapoid, o, eb))? {
            return Ok(false);
        }
        let c = pg::run(|eb| {
            pg::raw::col_track_made_before(snap.as_ptr(), own, u64::from(indexoid), u64::from(base_xid), eb)
        })?;
        Ok(c != 0 && (own || sift_cpg_xid_state(base_xid) == 1))
    }
}

pub(super) fn trk_test_hold_gate(gate_kind: c_int) -> Result<(), SiftError> {
    unsafe { pg::track_gate(i64::from(gate_kind)) }
}

pub(super) fn trk_check_err(heap: &HostRel, is_ctid: bool, why: Option<&str>) -> Result<(), SiftError> {
    let rname = unsafe { sift_pg_base::cstr::cstr_lossy(sift_cpg_rel_name(heap.as_ptr())) };
    let msg = if is_ctid {
        format!("track_changes: table \"{rname}\" is not a heap table")
    } else {
        format!("track_changes: table \"{rname}\" cannot be tracked")
    };
    let detail = if is_ctid {
        "track_changes = 'ctid' tombstones the heap address of a row version.".to_string()
    } else {
        format!("{}.", why.unwrap_or(""))
    };
    ereport_b2(
        PG_ERROR,
        ERRCODE_FEATURE_NOT_SUPPORTED,
        &msg,
        Some(&detail),
        Some("WITH (track_changes = 'off') builds the index without it: reads of the index check the heap."),
    )
}

pub(super) fn dv_init(index: &HostRel, old_rel: &HostRel) -> Result<DvCutInitC, SiftError> {
    unsafe {
        let xid = host_out(0u32, |o, eb| sift_cpg_cur_xid(o, eb))?;
        let cid = trk_stmt_cid()?;
        let c = pg::run(|eb| pg::raw::relation_info(index.as_ptr().cast(), old_rel.as_ptr().cast(), eb))?;
        let wb = sift_cpg_mem_budget(0, 1, 1);
        let flush_at = ((wb / 4).min(4 * 1024 * 1024) / 8).max(64) as u32;
        let mut cut_leaf = c.0 as c_int;
        let cut_att = c.3 as i16;
        if cut_leaf >= 0 && cut_att == 0 {
            cut_leaf = -1;
        }
        Ok(DvCutInitC { flush_at, xid, cid, cut_leaf, cut_att, cut_name: c.2, cut_def_ptr: c.1.cast() })
    }
}

pub(super) unsafe fn dv_slot_cut_val(
    slot: &HostSlot,
    upto: i16,
    cut_att: i16,
    cut_def: *const c_void,
    cut_name: bool,
) -> Result<Option<i64>, SiftError> {
    let c = unsafe {
        pg::run(|eb| {
            pg::raw::slot_getsomeattrs(
                slot.as_ptr().cast(),
                i64::from(upto),
                i64::from(cut_att),
                cut_def.cast(),
                cut_name,
                eb,
            )
        })?
    };
    Ok((!c.0).then_some(c.1))
}

pub(super) fn dv_dir_read(
    index: &HostRel,
    cut_leaf: c_int,
    has_val: bool,
    has_null: bool,
    lo: i64,
    hi: i64,
) -> Result<TrackDirSnap, SiftError> {
    unsafe {
        let snap = pg::run(|eb| {
            pg::raw::col_key_range_by(i64::from(cut_leaf), has_val, has_null, lo, hi, index.as_ptr().cast(), eb)
        })?;
        let mut guard =
            TrackDirSnap { snap: snap.cast(), partial: (*snap.cast::<CSiftDirSnapshot>()).partial, segs: Vec::new() };
        let mut nsegs = 0;
        let raw_segs = sift_r3_dir_segs(snap.cast(), &mut nsegs);
        let slice = opt_slice(raw_segs, nsegs.max(0) as usize);
        guard.segs.reserve(slice.len());
        for e in slice {
            guard.segs.push(TrackSegInfoC::from_entry(e));
        }
        Ok(guard)
    }
}

pub(super) fn dv_append_many(index: &HostRel, log: &HostF1Log, ents: &[SiftTombC]) -> Result<(), SiftError> {
    unsafe { pg::tomb_append_many(index.as_ptr().cast(), log.as_ptr(), ents.as_ptr().cast(), ents.len() as i64) }
}

pub(super) fn dv_lock_tomb(index: &HostRel) -> Result<TombLockGuard<'_>, SiftError> {
    unsafe { host_result!(sift_cpg_lock_page(index.as_ptr(), SIFT_TOMB_LOCK_BLKNO, SHARE_LOCK))? };
    Ok(TombLockGuard(index))
}

pub(super) fn dv_stamp_format(index: &HostRel, log: &HostF1Log, fmt: u8) -> Result<(), SiftError> {
    unsafe {
        let p = log.as_ptr().cast::<*mut c_void>();
        let (cxt, dir_slot) = (*p, *p.add(1));
        sift_rs_f1_dir_reload(index.as_ptr(), dir_slot.cast(), cxt.cast())?;
        let cur_dir = *dir_slot.cast::<*const c_void>();
        let e = sift_cpg_tomb_find_seg(cur_dir.cast());
        if !e.is_null() && (*e).format < fmt {
            pg::run(|eb| pg::raw::tomb_set_format(index.as_ptr().cast(), u64::from(fmt), eb))?;
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn dv_encode_into(
    slots_ptr: &mut *mut SiftTombC,
    nslots: &mut u32,
    capslots: &mut u32,
    mcxt: McxtRef<'_>,
    seg_gen: u64,
    unit: u32,
    xid: u32,
    cid: u32,
    rows: &[u32],
) -> Result<(), SiftError> {
    unsafe {
        sift_dv_encode(SiftDvEncodeArgs {
            out: &mut *ptr::from_mut(slots_ptr).cast(),
            nout: nslots,
            cap: capslots,
            cxt: Some(mcxt),
            generation: seg_gen,
            part: unit,
            xid,
            cid,
            rows,
            n: rows.len() as u32,
        })
        .map(|_| ())
    }
}

pub(super) fn dv_addr_idx_make(keys: &[u64], mcxt: McxtRef<'_>) -> Result<*mut c_void, SiftError> {
    unsafe { pg::maint_memory_context_switch_to(mcxt.as_ptr(), keys.as_ptr().cast(), keys.len() as u64) }
}

pub(super) fn dv_mem_begin(mcxt: McxtRef<'_>) -> Result<SiftMemTrackerC, SiftError> {
    host_out(SiftMemTrackerC::default(), |o, eb| unsafe {
        let budget = sift_cpg_mem_budget(0, 1, 1);
        sift_r3_mem_init_sub(o, c"col_dead_keys".as_ptr(), mcxt.as_ptr(), budget, eb)
    })
}

pub(super) fn dv_mem_check(mt: &mut SiftMemTrackerC) -> Result<(), SiftError> {
    unsafe { host_result!(sift_r3_mem_assert_within(mt)) }
}

pub(super) fn dv_test_phase_wait() -> Result<(), SiftError> {
    unsafe { pg::run(|eb| pg::raw::delete_wait(eb)) }
}

pub(super) fn rows_register_hooks() -> Result<(), SiftError> {
    unsafe { pg::run(|eb| pg::raw::rowmemo_reset(eb)) }
}

pub(super) fn rows_test_no_track() -> bool {
    unsafe { pg::rows_test_no_track() }.1
}

pub(super) fn rows_test_no_supersede() -> bool {
    unsafe { pg::rows_test_no_track() }.2
}

pub(super) fn rows_trigger_index(tg_oid: u32) -> Result<(u32, [u32; 2], bool), SiftError> {
    unsafe {
        let idx = host_out(INVALID_OID, |o, eb| sift_rs_col_track_trigger_index(tg_oid, o, eb))?;
        let c = pg::run(|eb| pg::raw::track_hash(u64::from(idx), eb))?;
        Ok((idx, [c.1 as u32, c.2 as u32], c.0 != 0))
    }
}

pub(super) fn rows_orphan_fired() -> Result<(), SiftError> {
    crate::track::drop::sift_rs_col_track_orphan_fired()
}

pub(super) fn rows_index_live(indexoid: u32) -> Result<bool, SiftError> {
    Ok(unsafe { pg::col_track_index_live(u64::from(indexoid))? } != 0)
}

pub(super) fn rows_quarantine_skips(index: &HostRel) -> bool {
    unsafe { pg::quarantine_skips(index.as_ptr().cast()) != 0 }
}

pub(super) fn rows_finish_row_trigger(
    index: &HostRel,
    tg_rel: &HostRel,
    tg_tuple: Option<&HeapTupleData>,
    hot: bool,
    trig_is_heap_only: bool,
    blk: u32,
    off: u16,
) -> Result<(), SiftError> {
    let tup_p = tg_tuple.map_or(ptr::null_mut(), |t| ptr::from_ref(t).cast_mut());
    unsafe {
        pg::item_pointer_set(
            index.as_ptr().cast(),
            tg_rel.as_ptr().cast(),
            hot,
            u64::from(blk),
            u64::from(off),
            trig_is_heap_only,
            tup_p.cast(),
        )
    }
    .map(|_| ())
}

pub(super) fn rows_stmt_superseded(
    index: &HostRel,
    heap: &HostRel,
    old_rel: &HostRel,
    updatedcols: Option<&PgBitmapset>,
    fired_by_update: bool,
) -> Result<bool, SiftError> {
    let ucols_p = updatedcols.map_or(ptr::null_mut(), PgBitmapset::as_ptr);
    let c = unsafe {
        pg::col_row_key_attno(
            index.as_ptr().cast(),
            heap.as_ptr().cast(),
            old_rel.as_ptr().cast(),
            ucols_p.cast(),
            fired_by_update,
        )?
    };
    Ok(c != 0)
}

#[inline]
pub(super) fn rows_table_open(oid: u32, lockmode: c_int) -> Result<OpenTableGuard, SiftError> {
    let p = host_out(ptr::null_mut(), |o, eb| unsafe { sift_cpg_table_open(oid, lockmode, o, eb) })?;
    let nn = NonNull::new(p).ok_or_else(|| SiftError::invariant("null opened table"))?;
    Ok(OpenTableGuard(nn, 0))
}

pub(super) fn rows_trigger_protocol_err() -> Result<(), SiftError> {
    ereport_b2(
        PG_ERROR,
        ERRCODE_TRIGGER_PROTOCOL,
        "sift.col_track_old_rows is the trigger of an index option: AFTER UPDATE or DELETE, FOR EACH STATEMENT with an old table, or FOR EACH ROW",
        None,
        None,
    )
}
