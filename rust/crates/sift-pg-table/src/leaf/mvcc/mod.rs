use sift_pg_base::zero::FromZeros;
mod vis;
use crate::common::{INVALID_BLOCK_NUMBER, SIFT_PD_TID_MASK, SNAPSHOT_ANY, SNAPSHOT_DIRTY, SNAPSHOT_MVCC};
use crate::f2::chain_cache::with_pending_log;
use crate::f2::mvcc::sift_rs_tbl_f2_vis_begin;
use crate::f2::pend_probe::sift_rs_f2_dense_vblock_mark;
use crate::host::{
    entry_current_inner, locate_checked_packed_res, sift_dv_find, sift_dv_mask64, sift_f2_gbuf_unref,
    sift_horizon_read_unguard, sift_r3_gbuf_tids, sift_r3_pdel_idx_build, sift_r3_pend_del_read_chain,
    sift_r3_pin_dv_granule, sift_r3_pin_tidx, sift_r3_stage_flush, sift_rs_r3_horizon_read_guard,
    sift_stage_find_delete, sift_stage_peek, sift_vis_part_inserts_settled, sift_vis_snap_xmin, sift_xid_cache_init,
    sift_xid_cache_status, store_open_impl, visit_granules_res,
};
pub use crate::leaf::mvcc::vis::*;
use crate::leaf::{
    CSiftF2PackedTry, CSiftPendDelIndex, FIRST_NORMAL_XID, SIFT_PD_TID_SUCC, SIFT_TBL_OFFMASK_WORDS,
    SIFT_TBL_ROWS_PER_VBLOCK, SIFT_XSTAT_COMMITTED, SIFT_XSTAT_SELF, dvd_part_takes, hold_location, pdel_idx_has,
    pdel_idx_may_hit_granule, ser_op, sift_f2_pg_gate, sift_f2_pg_phase_visit_tbl, sift_f2_pg_point,
    sift_f2_pg_slot_tid, sift_f2_pg_xid_flags, sift_f2_pg_xid_nonmvcc_sees,
};
use crate::lock::api::sift_tbl_rowlock_dirty_probe;
use crate::types::{CSiftF2GranuleBuf, CSiftF2Loc, CSiftPartTailView, CSiftPartitionEntry, CSiftTblVis};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_host::SiftError;
const SIFT_F2_GATE_POINT_DELETE: c_int = 37;
const SIFT_F2_GATE_LOCATE_VISIBLE: c_int = 73;
use crate::leaf::cache::find_pending_delete;
use crate::leaf::lock::wait_staged as sift_tbl_f2_wait_staged;
use crate::leaf::{snap_curcid_of, snap_dirty as dsave, snap_set_dirty, snap_type_of};
fn drest(snap: &sift_abi::HostSnap, (xmin, xmax, tok): (u32, u32, u32)) {
    snap_set_dirty(snap, xmin, xmax, tok);
}
#[inline]
fn xid_is_normal(xid: u32) -> bool {
    xid >= FIRST_NORMAL_XID
}
#[inline]
unsafe fn chg_vis(vr: &mut CSiftTblVis, xid: u32, cid: u32, ins: bool) -> Result<bool, SiftError> {
    let stype = unsafe { snap_type_of(&*vr.snap) };
    if !xid_is_normal(xid) {
        return Ok(ins || stype != SNAPSHOT_ANY);
    }
    if stype != SNAPSHOT_MVCC {
        return Ok(unsafe { sift_f2_pg_xid_nonmvcc_sees(&*vr.snap.cast(), xid, ins) });
    }
    let vis = if vr.xc.is_mvcc {
        let status = unsafe { sift_xid_cache_status(&mut vr.xc, xid) };
        status == SIFT_XSTAT_COMMITTED || (status == SIFT_XSTAT_SELF && cid < unsafe { snap_curcid_of(&*vr.snap) })
    } else {
        unsafe { sift_f2_pg_xid_nonmvcc_sees(&*vr.xc.snap.cast(), xid, ins) }
    };
    if vis {
        return Ok(true);
    }
    if vr.serializable && (unsafe { sift_f2_pg_xid_flags(xid) } & 1) == 0 {
        unsafe { crate::leaf::ser_op(&*vr.rel, crate::leaf::Serializable::ConflictOut(&*vr.snap, xid)) }?;
    }
    Ok(false)
}
#[inline]
unsafe fn gbuf_tids_res(gb: &CSiftF2GranuleBuf) -> Result<&[u64], SiftError> {
    let mut ptr_out = ptr::null();
    unsafe { sift_r3_gbuf_tids(ptr::from_ref(gb).cast_mut().cast(), &mut ptr_out) }?;
    Ok(unsafe { sift_pg_base::guard::opt_slice(ptr_out, usize::from(gb.nrows)) })
}
#[inline]
unsafe fn pin_dv_granule_res<'a>(
    rel: &HostRel,
    g: &'a CSiftF2GranuleBuf,
) -> Result<Option<&'a crate::types::CDvGran>, SiftError> {
    if g.pin.is_null() {
        return Ok(None);
    }
    let mut out = ptr::null();
    unsafe {
        sift_r3_pin_dv_granule(rel.as_ptr(), g.pin.cast(), g.granule_id, &mut out)?;
        Ok(out.as_ref())
    }
}
unsafe fn pin_tidx_res<'a>(rel: &HostRel, g: &'a CSiftF2GranuleBuf) -> Result<&'a CSiftTidIndexEntry, SiftError> {
    let mut out = ptr::null();
    unsafe {
        let count = (*(*g.pin).part).hdr().ngranules as usize;
        sift_r3_pin_tidx(rel.as_ptr(), g.pin.cast(), &mut out)?;
        sift_pg_base::guard::opt_slice(out.cast(), count)
            .get(g.granule_id as usize)
            .ok_or_else(|| SiftError::corrupt_other_data("granule outside the TID index"))
    }
}
#[inline]
fn cnt_sel(sel: &[u64]) -> u16 {
    sel.iter().map(|word| word.count_ones() as u16).sum()
}
#[inline]
unsafe fn ins_all_vis(v: &CSiftTblVis, g: &CSiftF2GranuleBuf) -> bool {
    unsafe {
        if g.is_all_frozen {
            return true;
        }
        if g.pin.is_null() {
            return false;
        }
        let desc = &(*g.pin).desc;
        sift_vis_part_inserts_settled(desc, v.snap_xmin)
    }
}
unsafe fn dv_dead_res(v: &mut CSiftTblVis, dvg: &crate::types::CDvGran, r: u16) -> Result<bool, SiftError> {
    unsafe {
        let mut d = false;
        let e = sift_dv_find(dvg, r, &mut d);
        if !d {
            return Ok(false);
        }
        let (xm, cm) = if e.is_null() { (0u32, 0u32) } else { ((*e).xmax, (*e).cmax) };
        chg_vis(v, xm, cm, false)
    }
}
unsafe fn row_ins_res(v: &mut CSiftTblVis, g: &CSiftF2GranuleBuf, r: u16) -> Result<bool, SiftError> {
    unsafe {
        if g.is_all_frozen {
            return Ok(true);
        }
        if g.is_single_xact {
            return chg_vis(v, g.single_xmin, g.single_cmin, true);
        }
        let rv = *g.vers.add(usize::from(r));
        chg_vis(v, rv.xmin, rv.cmin, true)
    }
}
pub(crate) unsafe fn pend_dead_res(
    v: &mut CSiftTblVis,
    e: &CSiftPartitionEntry,
    ver: u64,
    tid: u64,
) -> Result<bool, SiftError> {
    unsafe {
        sift_f2_pg_phase_visit_tbl(0);
        if snap_type_of(&*v.snap) == SNAPSHOT_ANY {
            return Ok(false);
        }
        let (mut xm, mut cm, mut hs, mut sc) = (0u32, 0u32, false, 0u64);
        if sift_stage_find_delete(v.rel, tid, &mut xm, &mut cm, &mut hs, &mut sc) && chg_vis(v, xm, cm, false)? {
            return Ok(true);
        }
        sift_f2_pg_gate(SIFT_F2_GATE_POINT_DELETE);
        let epoch = if snap_curcid_of(&*v.snap) == v.pd_cid { v.pd_epoch } else { 0 };
        with_pending_log(&*v.rel, e, ver, epoch, |log| {
            Ok(find_pending_delete(log, tid, |xmax, cmax| chg_vis(v, xmax, cmax, false))?.is_some())
        })
    }
}
unsafe fn dirty_dead_res(
    v: &mut CSiftTblVis,
    g: &CSiftF2GranuleBuf,
    r: u16,
    e: &CSiftPartitionEntry,
    ver: u64,
    tid: u64,
) -> Result<bool, SiftError> {
    unsafe {
        if !g.pin.is_null() {
            let dptr: *const sift_pg_base::abi::sift_types::CSiftPartDesc =
                (&(*g.pin).desc as *const crate::types::CPartDesc).cast();
            if dvd_part_takes(&*dptr) {
                (*g.pin).dv_current.set(false);
            }
        }
        if let Some(dv) = pin_dv_granule_res(&*v.rel, g)?
            && dv_dead_res(v, dv, r)?
        {
            return Ok(true);
        }
        pend_dead_res(v, e, ver, tid)
    }
}
unsafe fn dirty_ins_res(
    v: &mut CSiftTblVis,
    g: &CSiftF2GranuleBuf,
    r: u16,
    e: &CSiftPartitionEntry,
    tid: u64,
) -> Result<bool, SiftError> {
    unsafe {
        snap_set_dirty(&*v.snap, 0, 0, 0);
        if !row_ins_res(v, g, r)? {
            return Ok(false);
        }
        sift_tbl_rowlock_dirty_probe(&*v.rel, tid, e, v.snap.cast())?;
        Ok(true)
    }
}
pub(crate) enum RowDeletes<'a> {
    Pending(Option<&'a CSiftPendDelIndex>),
    Entry(&'a CSiftPartitionEntry, u64),
}
pub(crate) unsafe fn row_vis_res(
    v: &mut CSiftTblVis,
    g: &CSiftF2GranuleBuf,
    r: u16,
    deletes: RowDeletes<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let dvg = pin_dv_granule_res(&*v.rel, g)?;
        let tid = gbuf_tids_res(g)?[usize::from(r)];
        if !row_ins_res(v, g, r)? {
            return Ok(false);
        }
        if let Some(dv) = dvg
            && dv_dead_res(v, dv, r)?
        {
            return Ok(false);
        }
        let dead = match deletes {
            RowDeletes::Entry(entry, ver) => pend_dead_res(v, entry, ver, tid)?,
            RowDeletes::Pending(index) => index.is_some_and(|px| pdel_idx_has(px, tid)),
        };
        Ok(!dead)
    }
}
pub fn vis_begin_init(vr: &mut CSiftTblVis, rel: &HostRel, snap: &sift_abi::HostSnap, ep: u64) {
    vr.rel = rel.as_ptr();
    vr.snap = snap.as_ptr();
    unsafe { sift_xid_cache_init(&mut vr.xc, snap.as_ptr()) };
    vr.snap_xmin = unsafe { sift_vis_snap_xmin(snap.as_ptr()) };
    let ser = ser_op(rel, crate::leaf::Serializable::Needed(snap)).unwrap_or(false);
    vr.serializable = ser;
    let stype = snap_type_of(snap);
    vr.pd_epoch = if stype == SNAPSHOT_MVCC && !ser { ep } else { 0 };
    vr.pd_cid = snap_curcid_of(snap);
}
pub unsafe fn delta_visible(vr: &mut CSiftTblVis, xmin: u32, cid: u32) -> bool {
    let stype = unsafe { snap_type_of(&*vr.snap) };
    if stype == SNAPSHOT_DIRTY || stype == SNAPSHOT_ANY {
        return !xid_is_normal(xmin) || (unsafe { sift_f2_pg_xid_flags(xmin) } & 0b101) != 0;
    }
    unsafe { chg_vis(vr, xmin, cid, true).unwrap_or(false) }
}
pub unsafe fn pending_index_head_res<'a>(
    rel: &'a HostRel,
    pid: u64,
    head: u32,
    snap: &sift_abi::HostSnap,
) -> Result<Option<sift_pg_base::pg::borrow::PgRef<'a, CSiftPendDelIndex>>, SiftError> {
    unsafe {
        let staged = sift_stage_peek(rel.as_ptr()).as_ref().map_or(&[][..], |stage| &stage.dels[..]);
        let stype = snap_type_of(snap);
        if (head == INVALID_BLOCK_NUMBER && staged.is_empty()) || stype == SNAPSHOT_ANY {
            return Ok(None);
        }
        let mut v: CSiftTblVis = FromZeros::new_zeroed();
        let ds = dsave(snap);
        sift_rs_tbl_f2_vis_begin(&mut v, rel, snap);
        let mut n: c_int = 0;
        let mut recs = ptr::null_mut();
        let res = (|| -> Result<Option<sift_pg_base::pg::borrow::PgRef<'a, CSiftPendDelIndex>>, SiftError> {
            if head != INVALID_BLOCK_NUMBER {
                sift_r3_pend_del_read_chain(
                    rel.as_ptr(),
                    pid,
                    head,
                    ptr::null_mut(),
                    &mut n,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    false,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut recs,
                )?;
            }
            let mut dead = Vec::with_capacity(n.max(0) as usize + staged.len());
            for &rec in sift_pg_base::guard::opt_slice(recs, n.max(0) as usize) {
                if (rec.tid & SIFT_PD_TID_SUCC) == 0 && chg_vis(&mut v, rec.xmax, rec.cmax, false)? {
                    dead.push(rec.tid & SIFT_PD_TID_MASK);
                }
            }
            for rec in staged {
                if chg_vis(&mut v, rec.xmax, rec.cmax, false)? {
                    dead.push(rec.tid);
                }
            }
            if dead.is_empty() {
                return Ok(None);
            }
            let mut idx = ptr::null_mut();
            sift_r3_pdel_idx_build(dead.as_ptr(), dead.len() as i32, &mut idx)?;
            Ok(sift_pg_base::pg::borrow::PgRef::from_raw(idx.cast()))
        })();
        if !recs.is_null() {
            crate::host::pg_free(recs.cast());
        }
        if stype == SNAPSHOT_DIRTY {
            drest(snap, ds);
        }
        res
    }
}
pub unsafe fn vis_inserts_try(
    vr: &mut CSiftTblVis,
    g: &CSiftF2GranuleBuf,
    sel: &mut [u64; SIFT_DV_MASK_WORDS],
) -> Result<u16, SiftError> {
    let dirty = unsafe { snap_type_of(&*vr.snap) } == SNAPSHOT_DIRTY;
    let ds = if dirty { unsafe { dsave(&*vr.snap) } } else { (0, 0, 0) };
    let nrows = g.nrows as usize;
    let res = (|| -> Result<u16, SiftError> {
        unsafe {
            let (full, rem) = (nrows / 64, nrows & 63);
            *sel = core::array::from_fn(|w| {
                if w < full {
                    u64::MAX
                } else if w == full && rem > 0 {
                    (1u64 << rem) - 1
                } else {
                    0
                }
            });
            if ins_all_vis(vr, g) {
                return Ok(g.nrows);
            }
            if g.is_single_xact {
                if !chg_vis(vr, g.single_xmin, g.single_cmin, true)? {
                    sel.fill(0);
                }
            } else {
                for (r, &rv) in sift_pg_base::guard::opt_slice(g.vers, nrows).iter().enumerate() {
                    if !chg_vis(vr, rv.xmin, rv.cmin, true)? {
                        sel[r / 64] &= !(1u64 << (r % 64));
                    }
                }
            }
            Ok(cnt_sel(sel))
        }
    })();
    if dirty {
        unsafe { drest(&*vr.snap, ds) };
    }
    res
}
