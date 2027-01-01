use crate::cd::delta_events::sift_epq_ack_record;
use crate::cd::epq::{CSiftColDeltaLast, sift_epq_ack_drop};
#[cfg(feature = "testing")]
use crate::common::SEC_TID_HASH;
use crate::common::{TM_DELETED, TM_OK};
#[cfg(feature = "testing")]
use crate::common::{pg_strdup_in, tbl_pg_ptr};
use crate::f2::chain_cache::with_pending_log;
#[cfg(feature = "testing")]
use crate::host::sift_r3_part_open;
use crate::host::{
    locate_checked_packed_res, sift_dv_find, sift_f2_gbuf_hold, sift_f2_gbuf_unref, sift_f2_manifest_meta,
    sift_horizon_read_guard, sift_horizon_read_unguard, sift_part_section, sift_plan_cache_get,
    sift_r3_part_read_section_bytes, sift_r3_pin_dv_granule, sift_r3_stage_find_insert, sift_r3_stage_flush,
    sift_r3_stage_holds_in, sift_stage_find_delete, sift_vis_deleted, store_open_impl,
};
use crate::leaf::cache::find_pending_delete;
use crate::leaf::cd_exec::CSiftColDeltaWriters as CColDeltaWriters;
use crate::leaf::cd_exec::{cd_modify_verdict, sift_col_delta_latest_of};
use crate::leaf::cd_exec::{col_delta_ops_init, sift_col_delta_writers_of};
use crate::leaf::mvcc::delta_visible;
use crate::lock::api::sift_tbl_rowlock_peek;
use crate::row::orch::{CRowOp, sift_row_dead_to_all, sift_row_state_result};
use crate::row::state::SiftRowStateC;
use crate::types::{CSiftF2GranuleBuf, CSiftF2Loc, CSiftPart};
#[cfg(feature = "testing")]
use core::ffi::c_char;
use core::ffi::c_int;
#[cfg(feature = "testing")]
use core::fmt::Write as _;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CItemPointerData;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::{FROZEN_XID, INVALID_BLOCK_NUMBER};
use sift_host::SiftError;
#[cfg(feature = "testing")]
use sift_pg_base::abi::consts_shared::SEC_GRANULES;
use sift_pg_base::abi::consts_shared::SEC_ROW_PACK;
use sift_pg_base::guard::host_out;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::TransactionIdDidAbort;
use sift_shm::RelFileLocator;
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CRowVerEntry {
    xmin: u32,
    cmin: u32,
}
use crate::types::CSiftColDeltaVerdict as CColDeltaVerdict;
#[cfg(feature = "testing")]
const SIFT_F2_GATE_ROW_STATE: i32 = 35;
#[inline]
fn newer_deleter(xmax: u32) -> bool {
    xmax != 0 && !unsafe { TransactionIdDidAbort(xmax) }
}
#[inline]
fn rel_locator(rel: &HostRel) -> Result<RelFileLocator, SiftError> {
    let a = crate::f2::leaf_fast::locator(rel)?;
    Ok(RelFileLocator { spc_oid: a.tablespace as u32, db_oid: a.database as u32, rel_number: a.number as u32 })
}
unsafe fn read_state_inner(rel: &HostRel, tid: u64, loc: &CSiftF2Loc, rs: &mut SiftRowStateC) -> Result<(), SiftError> {
    *rs = crate::row::state::SiftRowStateC::default();
    let gb = unsafe { &*loc.gb.cast::<CSiftF2GranuleBuf>() };
    rs.found = true;
    rs.part_id = loc.entry.part_id;
    unsafe {
        let is_frozen = gb.is_all_frozen;
        let is_single = gb.is_single_xact;
        if is_frozen {
            rs.xmin = FROZEN_XID;
            rs.cmin = if is_single { gb.single_cmin } else { 0 };
        } else if is_single {
            rs.xmin = gb.single_xmin;
            rs.cmin = gb.single_cmin;
        } else {
            let vers = gb.vers.cast::<CRowVerEntry>();
            let v = *vers.add(usize::from(loc.row));
            rs.xmin = v.xmin;
            rs.cmin = v.cmin;
        }
        let pin = gb.pin;
        if !pin.is_null() {
            let d = &(*pin).desc;
            if d.dv_blk != INVALID_BLOCK_NUMBER
                && (u32::from(d.flags) & SIFT_PART_FLAG_DV_SETTLED) == 0
                && u64::from_ne_bytes(d._rest[0..8].try_into().unwrap_or([0; 8])) > 0
            {
                (*pin).dv_current.set(false);
            }
            let mut dvg = ptr::null();
            sift_r3_pin_dv_granule(rel, pin.cast(), gb.granule_id, &mut dvg)?;
            if !dvg.is_null() {
                let mut dead = false;
                let e = sift_dv_find(dvg, loc.row, &mut dead);
                if dead {
                    let dv_xmax = (*e).xmax;
                    if dv_xmax == 0 {
                        rs.xmax = FROZEN_XID;
                    } else if newer_deleter(dv_xmax) {
                        rs.xmax = dv_xmax;
                        rs.cmax = (*e).cmax;
                    }
                }
            }
        }
        let found = with_pending_log(&*rel, &loc.entry, loc.captured_version, 0, |log| {
            find_pending_delete(log, tid, |xmax, _| Ok(newer_deleter(xmax)))
        })?;
        if let Some(r) = found {
            rs.xmax = r.xmax;
            rs.cmax = r.cmax;
            rs.has_succ = r.successor.is_some();
            rs.succ = r.successor.unwrap_or_default();
        }
        let (mut sxm, mut scm, mut hs, mut sc) = (0u32, 0u32, false, 0u64);
        if sift_stage_find_delete(rel, tid, &mut sxm, &mut scm, &mut hs, &mut sc) {
            rs.xmax = sxm;
            rs.cmax = scm;
            rs.has_succ = hs;
            rs.succ = sc;
        }
    }
    Ok(())
}
unsafe fn col_delta_writers_rs(
    rel: &HostRel,
    snap: &sift_abi::HostSnap,
    loc: &CSiftF2Loc,
    tid: u64,
    delta_xid: u32,
    delta_cid: u32,
) -> CColDeltaWriters {
    unsafe {
        let mut vis: crate::types::CSiftTblVis = FromZeros::new_zeroed();
        crate::f2::mvcc::sift_rs_tbl_f2_vis_begin(&mut vis, rel, &*snap.as_ptr());
        let ops = col_delta_ops_init(Some(&mut vis));
        let mut w = sift_col_delta_writers_of(rel, &*loc, tid, &ops);
        if delta_xid != 0 {
            let pd = CSiftColDeltaLast { found: true, xid: delta_xid, cid: delta_cid };
            w.newest = pd;
            if delta_visible(&mut vis, pd.xid, pd.cid) {
                w.seen = pd;
            }
        }
        w
    }
}
#[repr(C)]
struct SysAttrCtxRs {
    snap: *mut sift_abi::HostSnap,
    locker: u32,
    state: SiftRowStateC,
    writers: CColDeltaWriters,
}
unsafe fn check_sysattr(rel: &HostRel, tid: u64, loc: &CSiftF2Loc, ctx: &mut SysAttrCtxRs) -> Result<(), SiftError> {
    unsafe {
        let peek = sift_tbl_rowlock_peek(&*rel, tid)?;
        ctx.locker = peek.locker;
        read_state_inner(&*rel, tid, loc, &mut ctx.state)?;
        ctx.writers = col_delta_writers_rs(&*rel, &*ctx.snap, loc, tid, peek.delta_xid, peek.delta_cid);
        Ok(())
    }
}
struct LockedRowCtxRs<'a> {
    cid: u32,
    raised: bool,
    snap: Option<&'a sift_abi::HostSnap>,
    tmfd: &'a mut crate::leaf::lock::TM_FailureData,
    verdict: CColDeltaVerdict,
}
unsafe fn check_locked(rel: &HostRel, tid: u64, loc: &CSiftF2Loc, r: &mut LockedRowCtxRs<'_>) -> Result<(), SiftError> {
    unsafe {
        #[cfg(feature = "testing")]
        crate::leaf::sift_f2_pg_gate(SIFT_F2_GATE_ROW_STATE)?;
        r.verdict = CColDeltaVerdict { result: TM_OK, ..Default::default() };
        if r.raised {
            let mut rs = crate::row::state::SiftRowStateC::default();
            read_state_inner(&*rel, tid, loc, &mut rs)?;
            r.verdict.result = sift_row_state_result(&rs, r.cid, r.tmfd, tid);
        }
        if r.verdict.result == TM_OK
            && let Some(snap) = r.snap
        {
            r.verdict = cd_modify_verdict(&*rel, loc, tid, r.cid, &*snap.as_ptr());
            if r.verdict.result != TM_OK {
                let failure = &mut *r.tmfd;
                (failure.xmax, failure.cmax) = (r.verdict.xmax, r.verdict.cmax);
                failure.ctid = CItemPointerData::from_u64(tid).into();
            }
        }
        Ok(())
    }
}
struct LocatedRow(CSiftF2Loc);
impl Drop for LocatedRow {
    fn drop(&mut self) {
        unsafe { sift_f2_gbuf_unref(self.0.gb) };
    }
}
impl LocatedRow {
    fn hold(self) -> CSiftF2Loc {
        let mut loc = self.0;
        loc.gb = unsafe { sift_f2_gbuf_hold(&*loc.gb.cast()) }.cast();
        core::mem::forget(self);
        loc
    }
}
fn locate_checked_rs(
    rel: &HostRel,
    tid: u64,
    mut check: impl FnMut(&HostRel, u64, &CSiftF2Loc) -> Result<(), SiftError>,
) -> Result<Option<LocatedRow>, SiftError> {
    unsafe {
        let store = store_open_impl(rel)?;
        let mut loc: CSiftF2Loc = FromZeros::new_zeroed();
        let ok =
            locate_checked_packed_res(rel, &*store, tid, Some(&mut |loc| check(rel, tid, loc)), None, &mut loc, None)?;
        Ok(ok.then(|| LocatedRow(loc)))
    }
}
pub(crate) unsafe fn row_state_at_inner(
    rel: &HostRel,
    tid: u64,
    initial: Option<&CSiftF2Loc>,
) -> Result<SiftRowStateC, SiftError> {
    let mut state = SiftRowStateC::default();
    if let Some(loc) = initial {
        let guarded = unsafe { sift_horizon_read_guard(rel.as_ptr()) };
        let result = unsafe { read_state_inner(rel, tid, loc, &mut state) };
        unsafe { sift_horizon_read_unguard(rel.as_ptr(), guarded) };
        result?;
    } else {
        if locate_checked_rs(rel, tid, |rel, tid, loc| unsafe { read_state_inner(rel, tid, loc, &mut state) })?
            .is_none()
        {
            return Ok(SiftRowStateC::default());
        }
    }
    Ok(state)
}
pub(crate) fn row_locked_result_inner(
    rel: &HostRel,
    tid: u64,
    cid: u32,
    raised: bool,
    snap: Option<&sift_abi::HostSnap>,
    tmfd: &mut crate::leaf::lock::TM_FailureData,
    locked: Option<&mut CSiftF2Loc>,
) -> Result<c_int, SiftError> {
    let mut r = LockedRowCtxRs { cid, raised, snap, tmfd, verdict: CColDeltaVerdict::default() };
    let Some(loc) = locate_checked_rs(rel, tid, |rel, tid, loc| unsafe { check_locked(rel, tid, loc, &mut r) })? else {
        if !raised && locked.is_none() {
            return Ok(TM_OK);
        }
        r.tmfd.ctid = CItemPointerData::from_u64(tid).into();
        return Ok(TM_DELETED);
    };
    if r.verdict.result == TM_OK
        && let Some(out) = locked
    {
        *out = loc.hold();
        if r.verdict.acked {
            sift_epq_ack_drop(rel_locator(rel)?, tid, cid);
        }
    }
    Ok(r.verdict.result)
}
pub fn row_op_impl(op: c_int, io: &mut CRowOp) -> Result<(), SiftError> {
    match op {
        1 => unsafe {
            let se = sift_part_section(io.p0.cast(), SEC_ROW_PACK);
            io.p1 = se as *mut _;
            io.u64_0 = if se.is_null() { 0 } else { (*se).len };
            io.i0 = i32::from((*io.p0.cast::<CSiftPart>()).hdr().ncols);
        },
        2 => unsafe {
            sift_r3_part_read_section_bytes(
                &*io.p0.cast(),
                sift_pg_col::host::types::OpenPart::borrow(io.p1.cast())?,
                &*io.p2.cast(),
                io.u64_0,
                sift_pg_base::guard::opt_slice_mut(io.p3.cast(), (io.u64_1) as usize),
            )?;
        },
        5 => {
            let mut ctx = SysAttrCtxRs {
                snap: io.p1.cast(),
                locker: 0,
                state: crate::row::state::SiftRowStateC::default(),
                writers: crate::leaf::cd_exec::CSiftColDeltaWriters::default(),
            };
            let located = locate_checked_rs(unsafe { &*io.p0.cast() }, io.u64_0, |rel, tid, loc| unsafe {
                check_sysattr(rel, tid, loc, &mut ctx)
            })?;
            if located.is_none() {
                unsafe {
                    let peek = sift_tbl_rowlock_peek(&*io.p0.cast(), io.u64_0)?;
                    ctx.locker = peek.locker;
                    ctx.state = crate::row::state::SiftRowStateC::default();
                    ctx.writers = crate::leaf::cd_exec::CSiftColDeltaWriters::default();
                    let (mut xn, mut cn, mut found) = (0u32, 0u32, false);
                    sift_r3_stage_find_insert(
                        &*io.p0.cast::<sift_abi::HostRel>(),
                        io.u64_0,
                        &mut xn,
                        &mut cn,
                        &mut found,
                    )?;
                    ctx.state.found = found;
                    ctx.state.xmin = xn;
                    ctx.state.cmin = cn;
                    let (mut sxm, mut scm, mut hs, mut sc) = (0u32, 0u32, false, 0u64);
                    if sift_stage_find_delete(
                        &*io.p0.cast::<sift_abi::HostRel>(),
                        io.u64_0,
                        &mut sxm,
                        &mut scm,
                        &mut hs,
                        &mut sc,
                    ) {
                        ctx.state.xmax = sxm;
                        ctx.state.cmax = scm;
                        ctx.state.has_succ = hs;
                        ctx.state.succ = sc;
                    }
                }
            }
            unsafe { *io.p2.cast::<SiftRowStateC>() = ctx.state };
            io.u32_0 = ctx.locker;
            io.b0 = ctx.writers.seen.found;
            io.u32_1 = ctx.writers.seen.xid;
            io.i0 = ctx.writers.seen.cid as i32;
            io.b1 = ctx.writers.newest.found;
            io.u64_0 = u64::from(ctx.writers.newest.xid) | (u64::from(ctx.writers.newest.cid) << 32);
        }
        6 => {
            let w = unsafe {
                col_delta_writers_rs(
                    &*io.p0.cast::<sift_abi::HostRel>(),
                    &*io.p1.cast::<sift_abi::HostSnap>(),
                    &*io.p2.cast(),
                    io.u64_0,
                    0,
                    0,
                )
            };
            io.b0 = w.seen.found;
            io.u32_0 = w.seen.xid;
            io.u32_1 = w.seen.cid;
        }
        7 => {
            unsafe { sift_r3_stage_flush(&*io.p0.cast::<sift_abi::HostRel>()) }?;
        }
        8 => {
            io.b0 = unsafe { sift_vis_deleted(io.u32_0, io.u32_1, io.p0.cast()) };
        }
        10 => {
            let mut last = crate::cd::epq::CSiftColDeltaLast::default();
            let located = locate_checked_rs(unsafe { &*io.p0.cast() }, io.u64_0, |rel, tid, loc| unsafe {
                last = sift_col_delta_latest_of(rel, loc, tid);
                Ok(())
            })?;
            io.b0 = false;
            if located.is_some() {
                drop(located);
                if last.found {
                    let rloc = rel_locator(unsafe { &*io.p0.cast() })?;
                    sift_epq_ack_record(rloc, io.u64_0, io.u32_0, last);
                }
                io.b0 = last.found;
            }
        }
        11 => {
            io.u32_0 = unsafe { sift_f2_manifest_meta(&*io.p0.cast()).npartitions };
        }
        12 => {
            io.b0 = crate::f2::pg::removable(io.p0.cast(), io.u32_0)?;
        }
        _ => {}
    }
    Ok(())
}
pub(crate) unsafe fn index_delete_tuples_inner(
    rel: &HostRel,
    delstate: &mut sift_abi::handles::TmIndexDeleteOp,
) -> Result<u32, SiftError> {
    let info = unsafe { crate::f2::pg::index_delete_info(rel, delstate) }?;
    let ndeltids = info.count.max(0) as usize;
    if ndeltids == 0 {
        return Ok(0);
    }
    let vistest = info.visibility.cast();
    let bottomup = info.bottomup;
    let space_goal = info.space.max(0);

    let mut tids = Vec::with_capacity(ndeltids);
    let mut already = Vec::with_capacity(ndeltids);
    let mut fspace = Vec::with_capacity(ndeltids);
    let mut held_arr = Vec::with_capacity(ndeltids);
    let mut found_xmax = vec![0u32; ndeltids];
    let mut is_dead = vec![false; ndeltids];

    for i in 0..ndeltids {
        let item = unsafe { crate::f2::leaf_fast::delete_item_meta(i, delstate) }?;
        let mut held = false;
        unsafe { sift_r3_stage_holds_in(rel, item.tid, item.tid, &mut held) }?;
        tids.push(item.tid);
        already.push(item.known);
        fspace.push(item.freespace);
        held_arr.push(held);
    }

    // Batch-probe partition pending-delete logs while holding the btree leaf
    // BUFFER_LOCK_EXCLUSIVE instead of doing per-TID L0 slab scans.
    let cx = host_out(ptr::null_mut(), |o, eb| unsafe {
        crate::host::sift_f2s3_chk_mcxt_create_try(c"sift f2 idxdel".as_ptr(), o, eb)
    })?;
    let guarded = unsafe { sift_horizon_read_guard(rel.as_ptr()) };
    let scan_res = (|| -> Result<(), SiftError> {
        let v = unsafe { &*sift_plan_cache_get(rel.as_ptr(), cx.cast()) };
        let nparts = v.npartitions();
        let mut freed: i32 = 0;
        for p in 0..nparts {
            if bottomup && freed >= space_goal {
                break;
            }
            let entry = &v.partitions()[p];
            unsafe {
                with_pending_log(&*rel, &*ptr::from_ref(entry).cast(), v.manifest_version, 0, |log| {
                    let Some(log) = log else {
                        return Ok(());
                    };
                    for i in 0..ndeltids {
                        if bottomup && freed >= space_goal {
                            break;
                        }
                        if held_arr[i] || is_dead[i] {
                            continue;
                        }
                        let found = find_pending_delete(Some(log), tids[i], |xmax, _| Ok(newer_deleter(xmax)))?;
                        if let Some(r) = found {
                            if crate::f2::pg::removable(vistest, r.xmax)? {
                                found_xmax[i] = r.xmax;
                                is_dead[i] = true;
                                freed = freed.saturating_add(fspace[i]);
                            }
                        }
                    }
                    Ok(())
                })?;
            }
        }
        Ok(())
    })();
    unsafe { sift_horizon_read_unguard(rel.as_ptr(), guarded) };
    let _ = unsafe { host_mcxt_delete(cx.cast()) };
    scan_res?;

    let (mut horizon, mut final_n) = (0u32, 0i32);
    for i in 0..ndeltids {
        let mut del = is_dead[i];
        let mut xmax = found_xmax[i];
        if !del && !bottomup && already[i] && !held_arr[i] {
            (del, xmax) =
                unsafe { sift_row_dead_to_all(rel, sift_pg_base::pg::borrow::PgRef::from_raw(vistest), tids[i]) };
        }
        let fin = unsafe {
            crate::f2::leaf_fast::mark_deleted(i, delstate, u64::from(del), u64::from(xmax), u64::from(horizon))
        }?;
        if del && sift_abi::xid::xid_is_normal(xmax) && fin.newer != 0 {
            horizon = xmax;
        }
        if fin.known != 0 {
            final_n = (i + 1) as i32;
        }
    }
    unsafe { crate::f2::leaf_fast::set_delete_count(final_n, delstate) };
    Ok(horizon)
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_test_f2_row_pack_parts_rs(relid: u32) -> *mut c_char {
    unsafe {
        tbl_pg_ptr(ptr::null_mut(), || {
            let id = u64::from(crate::f2::pg::require_relation(relid)?);
            let rel = crate::f2::pg::open_relation(id as u32, 1)?;
            let cx = crate::f2::pg::pack_context()?;
            let mut out = String::new();
            let res: Result<(), SiftError> = (|| {
                let v = &*sift_plan_cache_get(rel, cx);
                for p in 0..v.npartitions() {
                    let pid = v.partitions()[p].part_id as u32;
                    let _ = v.try_visit_parts(&*rel, p, |d| {
                        let part = sift_r3_part_open(&*rel, d.header_blk, d.part_gen, pid)?.into_raw();
                        let sg = sift_part_section(part, SEC_GRANULES);
                        let st = sift_part_section(part, SEC_TID_HASH);
                        let sp = sift_part_section(part, SEC_ROW_PACK);
                        let _ = writeln!(
                            out,
                            "{} {} {} {} {} {}",
                            d.level,
                            d.ext_flags,
                            d.nrows,
                            if sg.is_null() { 0 } else { (*sg).len },
                            if st.is_null() { 0 } else { (*st).len },
                            if sp.is_null() { 0 } else { (*sp).len },
                        );
                        Ok(core::ops::ControlFlow::Continue::<()>(()))
                    })?;
                }
                Ok(())
            })();
            let _ = host_mcxt_delete(cx);
            let _ = crate::f2::pg::close_relation(rel, 1);
            res?;
            pg_strdup_in(ptr::null_mut(), out.as_bytes())
        })
    }
}
