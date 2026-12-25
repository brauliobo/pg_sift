//! Direct Rust replacement for `src/host_pg/table_f2_mvcc_pg.c`.

#[path = "mvcc_vis.rs"]
mod vis;
pub(crate) use vis::*;

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::mf_rt_read::entry_current_inner;
use crate::f2_storage::store::store_open_impl;
use crate::f2_storage::store::types_scan::{CSiftF2GranuleBuf, CSiftTblVis};
use crate::f2d_storage_ffi::abi::CPendDelRec;
use crate::f2d_storage_ffi::abi_structs::{CSiftPartTailView, CSiftPartitionEntry};
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate::CSiftF2Loc;
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate_ops::{
    locate_checked_packed_res, visit_granules_res,
};
use crate::f2d_storage_ffi::part_vis_ffi::{sift_vis_part_inserts_settled, sift_vis_snap_xmin};
use crate::ffi_guard;
use crate::flip4_table_f2::lock_api::sift_tbl_rowlock_dirty_probe;
use crate::guard::host_try;
use crate::r3_core_ffi::horizon::{sift_horizon_read_unguard, sift_rs_r3_horizon_read_guard};
use crate::r3_core_ffi::xid_cache::{sift_xid_cache_init, sift_xid_cache_status};
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::stamp::{
    sift_r3_pdel_idx_build, sift_r3_pend_del_read_chain,
};
use crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_mask64;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_find;
use crate::r3_f2_gp_ffi::gbuf_ffi::dv::sift_r3_pin_dv_granule;
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::{
    sift_f2_gbuf_unref, sift_r3_gbuf_tids, sift_r3_pin_tidx,
};
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_switch;
use crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::{sift_r3_stage_flush, sift_stage_peek};
use crate::r3_f2_gp_ffi::l0_ffi::stage_del::sift_stage_find_delete;
use crate::r3_f2_gp_ffi::l0_ffi::{st_dels, st_ndels_mut};
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PackedTry, CSiftPendDelIndex, FIRST_NORMAL_XID, SIFT_PD_TID_SUCC,
    SIFT_TBL_OFFMASK_WORDS, SIFT_TBL_ROWS_PER_VBLOCK, SIFT_XSTAT_COMMITTED, SIFT_XSTAT_SELF,
    dvd_part_takes, hold_gbuf_try, pdel_idx_has, pdel_idx_may_hit_granule, sift_f2_pg_gate,
    sift_f2_pg_phase_visit_tbl, sift_f2_pg_point, sift_f2_pg_ser_op_try, sift_f2_pg_slot_tid,
    sift_f2_pg_snap_info, sift_f2_pg_snap_set_dirty, sift_f2_pg_xid_flags,
    sift_f2_pg_xid_nonmvcc_sees,
};
use crate::r3_tbl2_ffi::tbl_cache_util::sift_rs_f2_dense_vblock_mark;
use crate::r3_tbl2_ffi::tbl_chain_cache::sift_rs_pend_del_log;
use crate::r3_tbl2_ffi::tbl_mvcc::{sift_rs_mv_page_pdel_get, sift_rs_tbl_f2_vis_begin};
use crate::r3_tbl2_ffi::{
    INVALID_BLOCK_NUMBER, SIFT_PD_TID_MASK, SNAPSHOT_ANY, SNAPSHOT_DIRTY, SNAPSHOT_MVCC,
};

const SIFT_F2_GATE_POINT_DELETE: c_int = 37;
const SIFT_F2_GATE_LOCATE_VISIBLE: c_int = 73;

use crate::r3_tbl2_ffi::pg_leaf::cache::{
    sift_pend_del_log_newest, sift_pend_del_log_prev, sift_pend_del_log_rec,
};

use crate::r3_tbl2_ffi::pg_leaf::lock::wait_staged as sift_tbl_f2_wait_staged;

#[derive(Copy, Clone, Default)]
struct DirtySnap {
    xmin: u32,
    xmax: u32,
    tok: u32,
}

#[inline]
unsafe fn snap_type_of(snap: *mut c_void) -> c_int {
    let mut ty = 0;
    unsafe {
        sift_f2_pg_snap_info(
            snap,
            &mut ty,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
    }
    ty
}

#[inline]
unsafe fn snap_curcid_of(snap: *mut c_void) -> u32 {
    let mut cid = 0;
    unsafe {
        sift_f2_pg_snap_info(
            snap,
            ptr::null_mut(),
            &mut cid,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
    }
    cid
}

#[inline]
unsafe fn dsave(snap: *mut c_void) -> DirtySnap {
    let mut d = DirtySnap::default();
    unsafe {
        sift_f2_pg_snap_info(
            snap,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut d.xmin,
            &mut d.xmax,
            &mut d.tok,
        );
    }
    d
}

#[inline]
unsafe fn drest(snap: *mut c_void, d: DirtySnap) {
    unsafe { sift_f2_pg_snap_set_dirty(snap, d.xmin, d.xmax, d.tok) };
}

#[inline]
fn xid_is_normal(xid: u32) -> bool {
    xid >= FIRST_NORMAL_XID
}

#[inline]
unsafe fn chg_vis(v: *mut CSiftTblVis, xid: u32, cid: u32, ins: bool) -> Result<bool, SiftError> {
    let vr = unsafe { &mut *v };
    let stype = unsafe { snap_type_of(vr.snap) };
    if !xid_is_normal(xid) {
        return Ok(ins || stype != SNAPSHOT_ANY);
    }
    if stype != SNAPSHOT_MVCC {
        return Ok(unsafe { sift_f2_pg_xid_nonmvcc_sees(vr.snap, xid, ins) });
    }
    let vis = if vr.xc.is_mvcc {
        let status = unsafe { sift_xid_cache_status(&mut vr.xc, xid) };
        status == SIFT_XSTAT_COMMITTED
            || (status == SIFT_XSTAT_SELF && cid < unsafe { snap_curcid_of(vr.snap) })
    } else {
        unsafe { sift_f2_pg_xid_nonmvcc_sees(vr.xc.snap, xid, ins) }
    };
    if vis {
        return Ok(true);
    }
    if vr.serializable && (unsafe { sift_f2_pg_xid_flags(xid) } & 1) == 0 {
        host_try(|eb| unsafe {
            sift_f2_pg_ser_op_try(vr.rel, vr.snap, u64::from(xid), 1, ptr::null_mut(), eb)
        })?;
    }
    Ok(false)
}

#[inline]
unsafe fn gbuf_tids_res(gb: *mut CSiftF2GranuleBuf) -> Result<*const u64, SiftError> {
    let mut ptr_out: *const u64 = ptr::null();
    host_try(|eb| unsafe { sift_r3_gbuf_tids(gb.cast(), &mut ptr_out, eb) })?;
    Ok(ptr_out)
}

#[inline]
unsafe fn pin_dv_granule_res(
    rel: *mut c_void,
    pin: *mut c_void,
    gid: u32,
) -> Result<*const crate::r3_f2_gp_ffi::delvec_ffi::CDvGran, SiftError> {
    let mut out = ptr::null();
    host_try(|eb| unsafe { sift_r3_pin_dv_granule(rel, pin, gid, &mut out, eb) })?;
    Ok(out)
}

#[inline]
unsafe fn pin_tidx_res(
    rel: *mut c_void,
    pin: *mut c_void,
) -> Result<*const CSiftTidIndexEntry, SiftError> {
    let mut out: *const c_void = ptr::null();
    host_try(|eb| unsafe { sift_r3_pin_tidx(rel, pin, &mut out, eb) })?;
    Ok(out.cast())
}

#[inline]
fn cnt_sel(sel: *const u64) -> u16 {
    let mut n = 0u16;
    for w in 0..SIFT_DV_MASK_WORDS {
        n += unsafe { (*sel.add(w)).count_ones() as u16 };
    }
    n
}

#[inline]
unsafe fn ins_all_vis(v: *const CSiftTblVis, gb: *const CSiftF2GranuleBuf) -> bool {
    let g = unsafe { &*gb };
    if g.is_all_frozen {
        return true;
    }
    if g.pin.is_null() {
        return false;
    }
    let desc = unsafe { &(*g.pin).desc };
    unsafe { sift_vis_part_inserts_settled(desc, (*v).snap_xmin) }
}

unsafe fn dv_dead_res(
    v: *mut CSiftTblVis,
    dvg: *const crate::r3_f2_gp_ffi::delvec_ffi::CDvGran,
    r: u16,
) -> Result<bool, SiftError> {
    let mut d = false;
    let e = unsafe { sift_dv_find(dvg, r, &mut d) };
    if !d {
        return Ok(false);
    }
    let (xm, cm) = if e.is_null() {
        (0u32, 0u32)
    } else {
        unsafe { ((*e).xmax, (*e).cmax) }
    };
    unsafe { chg_vis(v, xm, cm, false) }
}

unsafe fn row_ins_res(
    v: *mut CSiftTblVis,
    gb: *const CSiftF2GranuleBuf,
    r: u16,
) -> Result<bool, SiftError> {
    let g = unsafe { &*gb };
    if g.is_all_frozen {
        return Ok(true);
    }
    if g.is_single_xact {
        return unsafe { chg_vis(v, g.single_xmin, g.single_cmin, true) };
    }
    let rv = unsafe { *g.vers.add(usize::from(r)) };
    unsafe { chg_vis(v, rv.xmin, rv.cmin, true) }
}

unsafe fn pend_dead_res(
    v: *mut CSiftTblVis,
    e: *const CSiftPartitionEntry,
    ver: u64,
    tid: u64,
) -> Result<bool, SiftError> {
    let vr = unsafe { &*v };
    unsafe { sift_f2_pg_phase_visit_tbl(0) };
    if unsafe { snap_type_of(vr.snap) } == SNAPSHOT_ANY {
        return Ok(false);
    }
    let (mut xm, mut cm, mut hs, mut sc) = (0u32, 0u32, false, 0u64);
    if unsafe { sift_stage_find_delete(vr.rel, tid, &mut xm, &mut cm, &mut hs, &mut sc) }
        && unsafe { chg_vis(v, xm, cm, false)? }
    {
        return Ok(true);
    }
    unsafe { sift_f2_pg_gate(SIFT_F2_GATE_POINT_DELETE) };
    let epoch = if unsafe { snap_curcid_of(vr.snap) } == vr.pd_cid {
        vr.pd_epoch
    } else {
        0
    };
    let mut log: *const c_void = ptr::null();
    host_try(|eb| unsafe { sift_rs_pend_del_log(vr.rel, e.cast(), ver, epoch, &mut log, eb) })?;
    let mut i = if log.is_null() {
        -1
    } else {
        unsafe { sift_pend_del_log_newest(log, tid) }
    };
    while i >= 0 {
        let rec = unsafe { &*sift_pend_del_log_rec(log, i) };
        if unsafe { chg_vis(v, rec.xmax, rec.cmax, false)? } {
            return Ok(true);
        }
        i = unsafe { sift_pend_del_log_prev(log, i) };
    }
    Ok(false)
}

unsafe fn dirty_dead_res(
    v: *mut CSiftTblVis,
    gb: *mut CSiftF2GranuleBuf,
    r: u16,
    e: *const CSiftPartitionEntry,
    ver: u64,
    tid: u64,
) -> Result<bool, SiftError> {
    let g = unsafe { &mut *gb };
    if !g.pin.is_null() {
        let dptr: *const crate::f2d_storage_ffi::abi_structs::CSiftPartDesc =
            unsafe { (&(*g.pin).desc as *const crate::f2d_storage_ffi::abi::CPartDesc).cast() };
        if dvd_part_takes(unsafe { &*dptr }) {
            unsafe { (*g.pin).dv_current = false };
        }
    }
    let dvg = if g.pin.is_null() {
        ptr::null()
    } else {
        unsafe { pin_dv_granule_res((*v).rel, g.pin.cast(), g.granule_id)? }
    };
    if !dvg.is_null() && unsafe { dv_dead_res(v, dvg, r)? } {
        return Ok(true);
    }
    if !e.is_null() && unsafe { pend_dead_res(v, e, ver, tid)? } {
        return Ok(true);
    }
    Ok(false)
}

unsafe fn dirty_ins_res(
    v: *mut CSiftTblVis,
    gb: *const CSiftF2GranuleBuf,
    r: u16,
    e: *const CSiftPartitionEntry,
    tid: u64,
) -> Result<bool, SiftError> {
    let vr = unsafe { &*v };
    unsafe { sift_f2_pg_snap_set_dirty(vr.snap, 0, 0, 0) };
    if !unsafe { row_ins_res(v, gb, r)? } {
        return Ok(false);
    }
    unsafe { sift_tbl_rowlock_dirty_probe(vr.rel, tid, e.cast(), vr.snap) };
    Ok(true)
}

unsafe fn row_vis_res(
    v: *mut CSiftTblVis,
    gb: *mut CSiftF2GranuleBuf,
    r: u16,
    pdel: *const CSiftPendDelIndex,
    e: *const CSiftPartitionEntry,
    ver: u64,
) -> Result<bool, SiftError> {
    let g = unsafe { &*gb };
    let dvg = if g.pin.is_null() {
        ptr::null()
    } else {
        unsafe { pin_dv_granule_res((*v).rel, g.pin.cast(), g.granule_id)? }
    };
    let tid = unsafe { *gbuf_tids_res(gb)?.add(usize::from(r)) };
    if !unsafe { row_ins_res(v, gb, r)? } {
        return Ok(false);
    }
    if !dvg.is_null() && unsafe { dv_dead_res(v, dvg, r)? } {
        return Ok(false);
    }
    let dead = if !e.is_null() {
        unsafe { pend_dead_res(v, e, ver, tid)? }
    } else {
        !pdel.is_null() && unsafe { pdel_idx_has(pdel, tid) }
    };
    Ok(!dead)
}

pub(crate) unsafe fn vis_rel(v: *mut c_void) -> *mut c_void {
    unsafe { (*v.cast::<CSiftTblVis>()).rel }
}

pub(crate) unsafe fn vis_begin_init(v: *mut c_void, rel: *mut c_void, snap: *mut c_void, ep: u64) {
    let vr = unsafe { &mut *v.cast::<CSiftTblVis>() };
    vr.rel = rel;
    vr.snap = snap;
    unsafe { sift_xid_cache_init(&mut vr.xc, snap) };
    vr.snap_xmin = unsafe { sift_vis_snap_xmin(snap) };
    let mut ser = false;
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_f2_pg_ser_op_try(rel, snap, 0, 0, &mut ser, &mut eb) };
    vr.serializable = ser;
    let stype = unsafe { snap_type_of(snap) };
    vr.pd_epoch = if stype == SNAPSHOT_MVCC && !ser {
        ep
    } else {
        0
    };
    vr.pd_cid = unsafe { snap_curcid_of(snap) };
}

pub(crate) unsafe fn vis_snap_type(v: *const c_void) -> c_int {
    unsafe { snap_type_of((*v.cast::<CSiftTblVis>()).snap) }
}

pub(crate) unsafe fn delta_visible(v: *mut c_void, xmin: u32, cid: u32) -> bool {
    let vr = unsafe { &mut *v.cast::<CSiftTblVis>() };
    let stype = unsafe { snap_type_of(vr.snap) };
    if stype == SNAPSHOT_DIRTY || stype == SNAPSHOT_ANY {
        return !xid_is_normal(xmin) || (unsafe { sift_f2_pg_xid_flags(xmin) } & 0b101) != 0;
    }
    unsafe { chg_vis(vr, xmin, cid, true).unwrap_or(false) }
}

pub(crate) unsafe fn pending_index_head_res(
    rel: *mut c_void,
    pid: u64,
    head: u32,
    snap: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let ts = unsafe { sift_stage_peek(rel) };
    let nst = if ts.is_null() {
        0
    } else {
        unsafe { *st_ndels_mut(ts.cast_mut()) }
    };
    let stype = unsafe { snap_type_of(snap) };
    if (head == INVALID_BLOCK_NUMBER && nst == 0) || stype == SNAPSHOT_ANY {
        return Ok(ptr::null_mut());
    }
    let mut v: CSiftTblVis = unsafe { zeroed() };
    let ds = unsafe { dsave(snap) };
    unsafe { sift_rs_tbl_f2_vis_begin((&mut v as *mut CSiftTblVis).cast(), rel, snap) };
    let mut n: c_int = 0;
    let mut recs: *mut CPendDelRec = ptr::null_mut();
    let res = (|| -> Result<*mut c_void, SiftError> {
        if head != INVALID_BLOCK_NUMBER {
            host_try(|eb| unsafe {
                sift_r3_pend_del_read_chain(
                    rel,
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
                    eb,
                )
            })?;
        }
        let mut dead = Vec::with_capacity((n.max(0) + nst.max(0)) as usize);
        for i in 0..n.max(0) as usize {
            let rec = unsafe { *recs.add(i) };
            if (rec.tid & SIFT_PD_TID_SUCC) == 0
                && unsafe { chg_vis(&mut v, rec.xmax, rec.cmax, false)? }
            {
                dead.push(rec.tid & SIFT_PD_TID_MASK);
            }
        }
        if !ts.is_null() && nst > 0 {
            let dels = st_dels(ts).cast::<crate::r3_f2_gp_ffi::l0_ffi::CStageDel>();
            for i in 0..nst as usize {
                let rec = unsafe { &*dels.add(i) };
                if unsafe { chg_vis(&mut v, rec.xmax, rec.cmax, false)? } {
                    dead.push(rec.tid);
                }
            }
        }
        if dead.is_empty() {
            return Ok(ptr::null_mut());
        }
        let mut idx = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_r3_pdel_idx_build(dead.as_ptr(), dead.len() as c_int, &mut idx, eb)
        })?;
        Ok(idx.cast())
    })();
    if !recs.is_null() {
        unsafe { crate::f2d_storage_ffi::abi::pg_free(recs.cast()) };
    }
    if stype == SNAPSHOT_DIRTY {
        unsafe { drest(snap, ds) };
    }
    res
}

pub(crate) unsafe fn pending_dead_try(
    v: *mut c_void,
    entry: *const c_void,
    ver: u64,
    tid: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let d = unsafe { pend_dead_res(v.cast(), entry.cast(), ver, tid)? };
        unsafe { *out = d };
        Ok(())
    })
}

pub(crate) unsafe fn vis_row_try(
    v: *mut c_void,
    gb: *mut c_void,
    row: u16,
    pdel: *const c_void,
    entry: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let ok = unsafe { row_vis_res(v.cast(), gb.cast(), row, pdel.cast(), entry.cast(), 0)? };
        unsafe { *out = ok };
        Ok(())
    })
}

pub(crate) unsafe fn vis_inserts_try(
    v: *mut c_void,
    gb: *mut c_void,
    sel: *mut u64,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let vr = unsafe { &mut *v.cast::<CSiftTblVis>() };
        let g = unsafe { &*gb.cast::<CSiftF2GranuleBuf>() };
        let dirty = unsafe { snap_type_of(vr.snap) } == SNAPSHOT_DIRTY;
        let ds = if dirty {
            unsafe { dsave(vr.snap) }
        } else {
            DirtySnap::default()
        };
        let nrows = g.nrows as usize;
        let full = nrows / 64;
        let rem = nrows & 63;
        for w in 0..SIFT_DV_MASK_WORDS {
            let word = if w < full {
                u64::MAX
            } else if w == full && rem > 0 {
                (1u64 << rem) - 1
            } else {
                0
            };
            unsafe { *sel.add(w) = word };
        }
        if unsafe { ins_all_vis(vr, g) } {
            unsafe { *out = g.nrows };
            return Ok(());
        }
        let res = (|| -> Result<u16, SiftError> {
            if g.is_single_xact {
                if !unsafe { chg_vis(vr, g.single_xmin, g.single_cmin, true)? } {
                    for w in 0..SIFT_DV_MASK_WORDS {
                        unsafe { *sel.add(w) = 0 };
                    }
                }
            } else {
                for r in 0..nrows {
                    let rv = unsafe { *g.vers.add(r) };
                    if !unsafe { chg_vis(vr, rv.xmin, rv.cmin, true)? } {
                        unsafe { *sel.add(r / 64) &= !(1u64 << (r % 64)) };
                    }
                }
            }
            Ok(cnt_sel(sel))
        })();
        if dirty {
            unsafe { drest(vr.snap, ds) };
        }
        unsafe { *out = res? };
        Ok(())
    })
}
