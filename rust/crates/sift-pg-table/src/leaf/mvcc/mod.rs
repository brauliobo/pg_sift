//! Direct Rust replacement for `src/host_pg/table_f2_mvcc_pg.c`.

mod vis;
pub use crate::leaf::mvcc::vis::*;

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::common::{
    INVALID_BLOCK_NUMBER, SIFT_PD_TID_MASK, SNAPSHOT_ANY, SNAPSHOT_DIRTY, SNAPSHOT_MVCC,
};
use crate::f2::chain_cache::sift_rs_pend_del_log;
use crate::f2::mvcc::{sift_rs_mv_page_pdel_get, sift_rs_tbl_f2_vis_begin};
use crate::f2::pend_probe::sift_rs_f2_dense_vblock_mark;
use crate::host::{
    entry_current_inner, locate_checked_packed_res, sift_dv_find, sift_dv_mask64,
    sift_f2_gbuf_unref, sift_horizon_read_unguard, sift_r3_gbuf_tids, sift_r3_mcxt_switch,
    sift_r3_pdel_idx_build, sift_r3_pend_del_read_chain, sift_r3_pin_dv_granule, sift_r3_pin_tidx,
    sift_r3_stage_flush, sift_rs_r3_horizon_read_guard, sift_stage_find_delete, sift_stage_peek,
    sift_vis_part_inserts_settled, sift_vis_snap_xmin, sift_xid_cache_init, sift_xid_cache_status,
    st_dels, st_ndels_mut, store_open_impl, visit_granules_res,
};
use crate::leaf::CSiftF2PackedTry;
use crate::leaf::CSiftPendDelIndex;
use crate::leaf::FIRST_NORMAL_XID;
use crate::leaf::SIFT_PD_TID_SUCC;
use crate::leaf::SIFT_TBL_OFFMASK_WORDS;
use crate::leaf::SIFT_TBL_ROWS_PER_VBLOCK;
use crate::leaf::SIFT_XSTAT_COMMITTED;
use crate::leaf::SIFT_XSTAT_SELF;
use crate::leaf::dvd_part_takes;
use crate::leaf::hold_gbuf_try;
use crate::leaf::pdel_idx_has;
use crate::leaf::pdel_idx_may_hit_granule;
use crate::leaf::sift_f2_pg_gate;
use crate::leaf::sift_f2_pg_phase_visit_tbl;
use crate::leaf::sift_f2_pg_point;
use crate::leaf::sift_f2_pg_ser_op_try;
use crate::leaf::sift_f2_pg_slot_tid;
use crate::leaf::sift_f2_pg_snap_info;
use crate::leaf::sift_f2_pg_snap_set_dirty;
use crate::leaf::sift_f2_pg_xid_flags;
use crate::leaf::sift_f2_pg_xid_nonmvcc_sees;
use crate::lock::api::sift_tbl_rowlock_dirty_probe;
use crate::types::{
    CSiftF2GranuleBuf, CSiftF2Loc, CSiftPartTailView, CSiftPartitionEntry, CSiftTblVis,
};

const SIFT_F2_GATE_POINT_DELETE: c_int = 37;
const SIFT_F2_GATE_LOCATE_VISIBLE: c_int = 73;

use crate::leaf::cache::sift_pend_del_log_newest;
use crate::leaf::cache::sift_pend_del_log_prev;
use crate::leaf::cache::sift_pend_del_log_rec;

use crate::leaf::lock::wait_staged as sift_tbl_f2_wait_staged;

#[derive(Copy, Clone, Default)]
struct DirtySnap {
    xmin: u32,
    xmax: u32,
    tok: u32,
}

#[inline]
unsafe fn snap_type_of(snap: *mut sift_abi::HostSnap) -> c_int {
    let mut ty = 0;
    unsafe {
        sift_f2_pg_snap_info(
            snap.cast(),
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
unsafe fn snap_curcid_of(snap: *mut sift_abi::HostSnap) -> u32 {
    let mut cid = 0;
    unsafe {
        sift_f2_pg_snap_info(
            snap.cast(),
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
unsafe fn dsave(snap: *mut sift_abi::HostSnap) -> DirtySnap {
    let mut d = DirtySnap::default();
    unsafe {
        sift_f2_pg_snap_info(
            snap.cast(),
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
unsafe fn drest(snap: *mut sift_abi::HostSnap, d: DirtySnap) {
    unsafe { sift_f2_pg_snap_set_dirty(snap.cast(), d.xmin, d.xmax, d.tok) };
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
        return Ok(unsafe { sift_f2_pg_xid_nonmvcc_sees(vr.snap.cast(), xid, ins) });
    }
    let vis = if vr.xc.is_mvcc {
        let status = unsafe { sift_xid_cache_status(&mut vr.xc, xid) };
        status == SIFT_XSTAT_COMMITTED
            || (status == SIFT_XSTAT_SELF && cid < unsafe { snap_curcid_of(vr.snap) })
    } else {
        unsafe { sift_f2_pg_xid_nonmvcc_sees(vr.xc.snap.cast(), xid, ins) }
    };
    if vis {
        return Ok(true);
    }
    if vr.serializable && (unsafe { sift_f2_pg_xid_flags(xid) } & 1) == 0 {
        unsafe { crate::leaf::serializable_check(vr.rel, vr.snap.cast(), u64::from(xid), 1) }?;
    }
    Ok(false)
}

#[inline]
unsafe fn gbuf_tids_res(gb: *mut CSiftF2GranuleBuf) -> Result<*const u64, SiftError> {
    let mut ptr_out = ptr::null();
    unsafe { sift_r3_gbuf_tids(gb.cast(), &mut ptr_out) }?;
    Ok(ptr_out)
}

#[inline]
unsafe fn pin_dv_granule_res(
    rel: *mut HostRel,
    pin: *mut c_void,
    gid: u32,
) -> Result<*const crate::types::CDvGran, SiftError> {
    sift_pg_base::guard::result_out(ptr::null(), |output| unsafe {
        sift_r3_pin_dv_granule(rel, pin, gid, output)
    })
}

#[inline]
unsafe fn pin_tidx_res(
    rel: *mut HostRel,
    pin: *mut c_void,
) -> Result<*const CSiftTidIndexEntry, SiftError> {
    let mut out = ptr::null();
    unsafe { sift_r3_pin_tidx(rel, pin, &mut out) }?;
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
unsafe fn ins_all_vis(v: &CSiftTblVis, gb: *const CSiftF2GranuleBuf) -> bool {
    let g = unsafe { &*gb };
    if g.is_all_frozen {
        return true;
    }
    if g.pin.is_null() {
        return false;
    }
    let desc = unsafe { &(*g.pin).desc };
    unsafe { sift_vis_part_inserts_settled(desc, v.snap_xmin) }
}

unsafe fn dv_dead_res(
    v: *mut CSiftTblVis,
    dvg: *const crate::types::CDvGran,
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
    let mut log = ptr::null();
    unsafe { sift_rs_pend_del_log(vr.rel, e.cast(), ver, epoch, &mut log) }?;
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
        let dptr: *const sift_pg_base::abi::sift_types::CSiftPartDesc =
            unsafe { (&(*g.pin).desc as *const crate::types::CPartDesc).cast() };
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
    unsafe { sift_f2_pg_snap_set_dirty(vr.snap.cast(), 0, 0, 0) };
    if !unsafe { row_ins_res(v, gb, r)? } {
        return Ok(false);
    }
    unsafe { sift_tbl_rowlock_dirty_probe(vr.rel, tid, e.cast(), vr.snap.cast()) };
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

pub unsafe fn vis_rel(v: *mut c_void) -> *mut c_void {
    unsafe { (*v.cast::<CSiftTblVis>()).rel.cast() }
}

pub unsafe fn vis_begin_init(
    v: *mut c_void,
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    ep: u64,
) {
    let vr = unsafe { &mut *v.cast::<CSiftTblVis>() };
    vr.rel = rel;
    vr.snap = snap;
    unsafe { sift_xid_cache_init(&mut vr.xc, snap) };
    vr.snap_xmin = unsafe { sift_vis_snap_xmin(snap) };
    let mut ser = false;
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_f2_pg_ser_op_try(rel, snap.cast(), 0, 0, &mut ser, &mut eb) };
    vr.serializable = ser;
    let stype = unsafe { snap_type_of(snap) };
    vr.pd_epoch = if stype == SNAPSHOT_MVCC && !ser {
        ep
    } else {
        0
    };
    vr.pd_cid = unsafe { snap_curcid_of(snap) };
}

pub unsafe fn vis_snap_type(v: *const c_void) -> c_int {
    unsafe { snap_type_of((*v.cast::<CSiftTblVis>()).snap) }
}

pub unsafe fn delta_visible(v: *mut c_void, xmin: u32, cid: u32) -> bool {
    let vr = unsafe { &mut *v.cast::<CSiftTblVis>() };
    let stype = unsafe { snap_type_of(vr.snap) };
    if stype == SNAPSHOT_DIRTY || stype == SNAPSHOT_ANY {
        return !xid_is_normal(xmin) || (unsafe { sift_f2_pg_xid_flags(xmin) } & 0b101) != 0;
    }
    unsafe { chg_vis(vr, xmin, cid, true).unwrap_or(false) }
}

pub unsafe fn pending_index_head_res(
    rel: *mut HostRel,
    pid: u64,
    head: u32,
    snap: *mut sift_abi::HostSnap,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ts = sift_stage_peek(rel);
        let nst = if ts.is_null() {
            0
        } else {
            *st_ndels_mut(ts.cast_mut())
        };
        let stype = snap_type_of(snap);
        if (head == INVALID_BLOCK_NUMBER && nst == 0) || stype == SNAPSHOT_ANY {
            return Ok(ptr::null_mut());
        }
        let mut v: CSiftTblVis = zeroed();
        let ds = dsave(snap);
        sift_rs_tbl_f2_vis_begin((&raw mut v).cast(), rel, snap);
        let mut n: c_int = 0;
        let mut recs = ptr::null_mut();
        let res = (|| -> Result<*mut c_void, SiftError> {
            if head != INVALID_BLOCK_NUMBER {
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
                )?;
            }
            let mut dead = Vec::with_capacity((n.max(0) + nst.max(0)) as usize);
            for &rec in sift_pg_base::guard::opt_slice(recs, n.max(0) as usize) {
                if (rec.tid & SIFT_PD_TID_SUCC) == 0 && chg_vis(&mut v, rec.xmax, rec.cmax, false)?
                {
                    dead.push(rec.tid & SIFT_PD_TID_MASK);
                }
            }
            if !ts.is_null() && nst > 0 {
                let dels = st_dels(ts);
                for rec in sift_pg_base::guard::opt_slice(dels, nst as usize) {
                    if chg_vis(&mut v, rec.xmax, rec.cmax, false)? {
                        dead.push(rec.tid);
                    }
                }
            }
            if dead.is_empty() {
                return Ok(ptr::null_mut());
            }
            let mut idx = ptr::null_mut();
            sift_r3_pdel_idx_build(dead.as_ptr(), dead.len() as c_int, &mut idx)?;
            Ok(idx)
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

pub unsafe fn pending_dead_try(
    v: *mut c_void,
    entry: *const c_void,
    ver: u64,
    tid: u64,
    out: &mut bool,
) -> Result<(), SiftError> {
    let d = unsafe { pend_dead_res(v.cast(), entry.cast(), ver, tid)? };
    *out = d;
    Ok(())
}

pub unsafe fn vis_row_try(
    v: *mut c_void,
    gb: *mut c_void,
    row: u16,
    pdel: *const c_void,
    entry: *const c_void,
    out: *mut bool,
) -> Result<(), SiftError> {
    let ok = unsafe { row_vis_res(v.cast(), gb.cast(), row, pdel.cast(), entry.cast(), 0)? };
    unsafe { *out = ok };
    Ok(())
}

pub unsafe fn vis_inserts_try(
    v: *mut c_void,
    gb: *mut c_void,
    sel: *mut u64,
    out: &mut u16,
) -> Result<(), SiftError> {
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
    if unsafe { ins_all_vis(&*(vr), g) } {
        *out = g.nrows;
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
            for (r, &rv) in unsafe { sift_pg_base::guard::opt_slice(g.vers, nrows) }
                .iter()
                .enumerate()
            {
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
    *out = res?;
    Ok(())
}
