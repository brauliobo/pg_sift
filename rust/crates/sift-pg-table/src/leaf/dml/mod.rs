use crate::common::CSiftTblF2Bulk;
use crate::host::{sift_f2_gbuf_unhold, sift_shm_register_before_exit};
use crate::rows::row_key;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
mod ops;
use crate::am::vm_clear_orphan::{sift_tbl_vm_clear, sift_tbl_vm_clear_ranges, sift_tbl_vm_orphan_note};
use crate::am::vm_recycle::{CSiftVmClearRange, sift_tbl_vm_recycle_confirm, sift_tbl_vm_recycle_pop};
use crate::am::wal::sift_tbl_check_publication;
use crate::cd::io::{sift_rs_col_delta_plan, sift_rs_col_delta_stage_plan};
use crate::common::INVALID_BLOCK_NUMBER;
use crate::f2::dml::{
    sift_rs_dml_tid_exit, sift_rs_dml_tid_subxact_end, sift_rs_dml_tid_xact_end, tid_touch_rs, vblocks_exhausted_err,
};
use crate::f2::engines::sift_rs_f2_dml_coalesce_tids;
use crate::f2::slot_fetch::{sift_rs_tbl_f2_store_locked_row, sift_rs_tbl_f2_tuple_fetch_row_version};
use crate::host::{
    pg_mcxt_delete, pg_mcxt_reset, sift_batch_flush_rows, sift_batch_route, sift_batch_row_bytes, sift_batch_vblocks,
    sift_f2_store_pack_row, sift_f2s3_chk_mcxt_create_try, sift_l0_slab_flush, sift_r3_mcxt_current,
    sift_r3_stage_add_batch, sift_r3_stage_cancel_tid, sift_r3_stage_delete, sift_r3_stage_delete_spec_abort,
    sift_r3_stage_delete_update, sift_r3_stage_discard, sift_r3_stage_flush, sift_r3_stage_flush_with_deletes,
    sift_r3_stage_get, sift_stage_bulk_budget, sift_stage_peek, sift_stage_rows, sift_stage_set_bulk,
    sift_subxact_callback, sift_tbl_vm_active, sift_tbl_vm_lease_open, sift_tbl_vm_lease_set, sift_tbl_vm_lease_wake,
    sift_xact_callback, store_open_impl,
};
pub use crate::leaf::dml::ops::*;
use crate::leaf::{
    CSiftF2PgIo, CSiftTblTidPool, RowChange, SIFT_TBL_ROWS_PER_VBLOCK, att_datum_equal, c_op, cell_of_datum,
    cur_xid_sub_trigs, hold_gbuf_try, make_single_slot, pgstat_count_delete, pgstat_count_insert, pgstat_count_update,
    sift_f2_pg_gate, sift_f2_pg_rel_info, sift_f2_pg_slot_tid, slot_get_all_attrs, slot_set_tid, snap_is_mvcc,
    tbl_extra, tbl_log_key, vblock_lease_take, write_citem,
};
use crate::lock::api::{sift_tbl_rowlock_spec_done, sift_tbl_rowlock_staged_flushed, sift_tbl_rowlock_staged_written};
use crate::lock::row::{
    RowLockModifyOut, sift_tbl_f2_lock_for_modify, sift_tbl_f2_record_delete, sift_tbl_f2_record_update,
};
use crate::lock::tier1::{
    sift_tbl_rowlock_is_escalated, sift_tbl_rowlock_mark_col_delta, sift_tbl_rowlock_set_staged,
    sift_tbl_rowlock_set_staged_range,
};
use crate::types::{CSiftF2Loc, CSiftF2Store, CStageBy, SIFT_TBL_VM_IDLE_LEASES};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::HostRel;
use sift_abi::agg::SIFT_CELL_STR;
use sift_abi::ffi::CItemPointerData;
use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, SIFT_PART_EXT_SLAB};
use sift_abi::pg::FROZEN_XID;
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::CSiftCell;
use sift_shm::RelFileLocator;
const SIFT_BULK_PACK_ROWS: usize = 64;
const SIFT_TBL_VBLOCK_FIRST_RESERVE: u32 = 1;
const SIFT_TBL_VBLOCK_RESERVE: u32 = 1024;
const SIFT_TBL_VBLOCK_BULK_RESERVE: u64 = 8192;
const SIFT_F2_GATE_BULK_INSERT: c_int = 17;
const SIFT_F2_GATE_LOCKED_FETCH: c_int = 33;
use crate::common::SIFT_CD_OK;
use crate::common::{TM_DELETED, TM_OK, TM_UPDATED};
use sift_pg_base::abi::consts::TABLE_INSERT_FROZEN;
use sift_pg_base::abi::consts_shared::SIFT_BATCH_DIRECT;
const LOCK_TUPLE_NO_KEY_EXCLUSIVE: c_int = 2;
use crate::common::LOCK_TUPLE_EXCLUSIVE;
pub const SIFT_TBL_ACT_INSERT: u32 = 0;
pub const SIFT_TBL_ACT_DELETE: u32 = 2;
pub const SIFT_TBL_ACT_UPDATE: u32 = 1;
pub const TU_NONE: c_int = 0;
pub const TU_ALL: c_int = 1;
const TU_SUMMARIZING: c_int = 2;
const FIRST_LOW_INVALID_ATT: c_int = -7;
const SIFT_MOVED_PARTITIONS_TID: u64 = 0xFFFF_FFFF_FFFD;
use crate::leaf::slot_fetch::sift_f2_slot_mark_written;
#[repr(C)]
struct CSiftTblBulkState {
    cells: *mut CSiftCell,
    keys: *mut [u8; SIFT_BOUND_BYTES],
    tids: *mut u64,
    elem: *mut *mut CSiftCell,
    batch_cx: *mut sift_abi::HostMemCtx,
    row_bytes: u64,
}
use crate::leaf::cd_exec::CSiftColDeltaPlan;
pub(crate) struct TidAllocator<'a> {
    rel: &'a HostRel,
    store: sift_pg_base::pg::borrow::PgRef<'a, crate::types::CSiftF2Store>,
    pub(crate) relid: u32,
    sub: u32,
    flags: u8,
}
impl<'a> TidAllocator<'a> {
    pub(crate) unsafe fn new(
        rel: &'a HostRel,
        store: sift_pg_base::pg::borrow::PgRef<'a, crate::types::CSiftF2Store>,
    ) -> Result<Self, SiftError> {
        let (mut relid, mut flags) = (0, 0);
        unsafe { sift_f2_pg_rel_info(rel.as_ptr(), ptr::null_mut(), &mut relid, ptr::null_mut(), &mut flags) };
        let (_, sub, _) = cur_xid_sub_trigs(None)?;
        Ok(Self { rel, store, relid, sub, flags })
    }
    fn epoch(&self) -> u64 {
        tid_touch_rs(self.relid, self.sub, self.flags & 1 != 0, self.flags & (1 << 5) != 0)
    }
}
unsafe extern "C" fn dml_xact_cb(ev: c_int, _a: *mut c_void) {
    sift_rs_dml_tid_xact_end(ev);
}
extern "C" fn dml_exit_cb(_c: c_int, _a: usize) {
    sift_rs_dml_tid_exit();
}
unsafe extern "C" fn dml_sub_cb(ev: c_int, m: u32, p: u32, _a: *mut c_void) {
    sift_rs_dml_tid_subxact_end(ev, m, p);
}
pub unsafe fn dml_register_tid_cbs() {
    unsafe {
        sift_xact_callback(Some(dml_xact_cb), ptr::null_mut());
        sift_subxact_callback(Some(dml_sub_cb), ptr::null_mut());
        sift_shm_register_before_exit(dml_exit_cb, 0);
    }
}
pub unsafe fn sift_tbl_f2_tid_reset(s: *mut c_void) {
    unsafe { (*tbl_extra(&*s.cast::<CSiftF2Store>())).pool = FromZeros::new_zeroed() };
}
fn bi_rbytes(s: &CSiftF2Store) -> u64 {
    let mut ns = 0i32;
    for c in 0..s.ncols.max(0) as usize {
        if unsafe { *s.kinds.add(c) } == SIFT_CELL_STR as i32 {
            ns += 1;
        }
    }
    sift_batch_row_bytes(s.ncols, ns, 24)
}
fn stage_by(xid: u32, cid: u32) -> Result<CStageBy, SiftError> {
    let (_, sub, _) = cur_xid_sub_trigs(None)?;
    Ok(CStageBy { xid, cid, sub, provisional: false, unchanged: false, _pad: [0; 2], row_bounds: ptr::null() })
}
use crate::leaf::helpers::alloc_cx;
use sift_pg_base::pg::McxtOps;
pub unsafe fn bi_stage_bulk_try(
    rel: &HostRel,
    store_p: *mut crate::types::CSiftF2Store,
    out: &mut *mut crate::types::CTxnStage,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (s, mut ts) = (&*store_p, ptr::null_mut());
        (sift_r3_stage_get(rel.as_ptr(), ptr::from_ref(&s.spec).cast(), &mut ts))?;
        let b = sift_stage_bulk_budget();
        let rows = sift_batch_flush_rows(b, bi_rbytes(s));
        sift_stage_set_bulk(ts, rows, b);
        *out = ts;
        Ok(())
    }
}
pub unsafe fn bi_bulk_insert_try(
    rel: &HostRel,
    store_p: *mut crate::types::CSiftF2Store,
    slots: &[&sift_abi::HostSlot],
    cid: u32,
    fr: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &*store_p;
        let x = &mut *tbl_extra(&*store_p);
        if x.bulk.is_null() {
            let cx = s.cx;
            let ncols = s.ncols.max(1) as usize;
            let mcxt = sift_pg_base::pg::McxtRef::from_raw(cx);
            let b_raw = alloc_cx(mcxt, size_of::<CSiftTblBulkState>(), true)?;
            let b = &mut *b_raw.cast::<CSiftTblBulkState>();
            b.cells = alloc_cx(mcxt, size_of::<CSiftCell>() * ncols * SIFT_BULK_PACK_ROWS, false)?.cast();
            b.keys = alloc_cx(mcxt, SIFT_BOUND_BYTES * SIFT_BULK_PACK_ROWS, false)?.cast();
            b.tids = alloc_cx(mcxt, 8 * SIFT_BULK_PACK_ROWS, false)?.cast();
            b.elem = if s.has_groups {
                alloc_cx(mcxt, size_of::<*mut CSiftCell>() * ncols * SIFT_BULK_PACK_ROWS, false)?.cast()
            } else {
                ptr::null_mut()
            };
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let mut bcx = ptr::null_mut();
            let r = sift_pg_base::host_result!(sift_f2s3_chk_mcxt_create_try(
                c"sift cache bulk insert batch".as_ptr(),
                &mut bcx
            ));
            drop(_old_mcxt);
            r?;
            b.batch_cx = bcx;
            b.row_bytes = bi_rbytes(s);
            x.bulk = b_raw.cast();
        }
        let b = &mut *x.bulk.cast::<CSiftTblBulkState>();
        let mut ts = ptr::null_mut();
        crate::leaf::dml::bi_stage_bulk_try(rel, store_p, &mut ts)?;
        let (cur_x, _, _) = cur_xid_sub_trigs(None)?;
        let xid = if fr { FROZEN_XID } else { cur_x };
        let by = stage_by(xid, if fr { 0 } else { cid })?;
        let store_ref = sift_pg_base::pg::borrow::PgRef::from_raw(store_p)
            .ok_or_else(|| SiftError::invariant("missing TID store"))?;
        let allocator = TidAllocator::new(&*rel, store_ref)?;
        allocator.ensure(slots.len() as u64)?;
        let run_res = (|| -> Result<(), SiftError> {
            let ncols = s.ncols.max(0) as usize;
            for batch in slots.chunks(SIFT_BULK_PACK_ROWS) {
                for (i, &slot) in batch.iter().enumerate() {
                    let (vals, nulls) = slot_get_all_attrs(slot)?;
                    let tid = allocator.next()?;
                    let packed = tid.to_u64();
                    sift_f2_store_pack_row(
                        rel.as_ptr(),
                        store_p,
                        b.batch_cx,
                        ptr::from_ref(&tid).cast(),
                        vals.cast(),
                        nulls.cast(),
                        true,
                        b.cells.add(i * ncols),
                        if b.elem.is_null() { ptr::null_mut() } else { b.elem.add(i * ncols) },
                        (*b.keys.add(i)).as_mut_ptr(),
                    );
                    *b.tids.add(i) = packed;
                    slot_set_tid(slot, packed, allocator.relid);
                }
                host_result!(sift_r3_stage_add_batch(
                    rel.as_ptr(),
                    ts,
                    batch.len() as i32,
                    b.keys,
                    b.tids,
                    by,
                    b.cells.cast(),
                    b.elem.cast()
                ))?;
                pg_mcxt_reset(b.batch_cx);
                sift_f2_pg_gate(SIFT_F2_GATE_BULK_INSERT);
                crate::leaf::check_interrupts()?;
            }
            Ok(())
        })();
        pg_mcxt_reset(b.batch_cx);
        run_res
    }
}
fn dml_tid_refill(rel: &HostRel, p: &mut CSiftTblTidPool, vb: u64, mn: u64) -> Result<bool, SiftError> {
    let rel_ptr = rel.as_ptr();
    let cloc = crate::leaf::file_locator(unsafe { &*rel_ptr });
    let sloc = RelFileLocator { spc_oid: cloc.spc_oid, db_oid: cloc.db_oid, rel_number: cloc.rel_number };
    let (mut got, mut tok) = (0u64, 0u64);
    let rec = unsafe { sift_tbl_vm_recycle_pop(rel_ptr, vb, mn, &mut got, &mut tok) };
    if rec != INVALID_BLOCK_NUMBER && got >= mn {
        if unsafe { sift_tbl_vm_active(rel_ptr) } {
            let mut r = CSiftVmClearRange { lo: rec, hi: rec + got as u32 - 1 };
            unsafe { sift_tbl_vm_clear_ranges(rel_ptr, &mut r, 1) };
        }
        p.next_vblock = u64::from(rec);
        p.end_vblock = u64::from(rec) + got;
        p.next_off = 1;
        unsafe {
            sift_tbl_vm_lease_set(rel_ptr, p.next_vblock);
            sift_tbl_vm_recycle_confirm(sloc, tok);
        }
        return Ok(false);
    }
    if tok != 0 {
        sift_tbl_vm_recycle_confirm(sloc, tok);
    }
    let (first, got, exhausted) = vblock_lease_take(rel, vb, mn)?;
    if exhausted {
        return Ok(true);
    }
    p.next_vblock = first;
    p.end_vblock = first + got;
    p.next_off = 1;
    unsafe { sift_tbl_vm_lease_set(rel_ptr, p.next_vblock) };
    Ok(false)
}
impl TidAllocator<'_> {
    pub(crate) fn next(&self) -> Result<CItemPointerData, SiftError> {
        unsafe {
            let ep = self.epoch();
            let (rel, store) = (self.rel.as_ptr(), self.store.as_ptr());
            if SIFT_TBL_VM_IDLE_LEASES.load(Ordering::Relaxed) > 0 {
                sift_tbl_vm_lease_wake(rel, store);
            }
            let p = &mut (*tbl_extra(&*store)).pool;
            if p.next_vblock >= p.end_vblock {
                sift_tbl_vm_lease_open(rel);
                let exhausted = if p.ensure_nrows > 0 && p.ensure_epoch == ep {
                    let nd = sift_batch_vblocks(p.ensure_nrows, 1);
                    p.ensure_nrows = 0;
                    dml_tid_refill(self.rel, p, nd.max(SIFT_TBL_VBLOCK_BULK_RESERVE.min(nd * 2)), nd)?
                } else {
                    p.ensure_nrows = 0;
                    p.refill_vblocks = (p.refill_vblocks.saturating_mul(4))
                        .max(SIFT_TBL_VBLOCK_FIRST_RESERVE)
                        .min(SIFT_TBL_VBLOCK_RESERVE);
                    dml_tid_refill(self.rel, p, u64::from(p.refill_vblocks), 1)?
                };
                if exhausted {
                    return Err(vblocks_exhausted_err(self.rel));
                }
            }

            if p.ensure_nrows > 0 {
                p.ensure_nrows -= 1;
            }
            let blk = p.next_vblock as u32;
            let tid = CItemPointerData::new(blk, p.next_off);
            p.next_off += 1;
            if u32::from(p.next_off) > SIFT_TBL_ROWS_PER_VBLOCK {
                p.next_vblock += 1;
                p.next_off = 1;
            }
            Ok(tid)
        }
    }
    fn ensure(&self, nr: u64) -> Result<(), SiftError> {
        unsafe {
            let ep = self.epoch();
            let (rel, store) = (self.rel.as_ptr(), self.store.as_ptr());
            if SIFT_TBL_VM_IDLE_LEASES.load(Ordering::Relaxed) > 0 {
                sift_tbl_vm_lease_wake(rel, store);
            }
            let p = &mut (*tbl_extra(&*store)).pool;
            let left = if p.end_vblock > p.next_vblock {
                (p.end_vblock - p.next_vblock) * u64::from(SIFT_TBL_ROWS_PER_VBLOCK)
                    - u64::from(p.next_off.saturating_sub(1))
            } else {
                0
            };
            p.ensure_nrows = 0;
            if left == 0 && nr > 0 {
                let nd = sift_batch_vblocks(nr, 1);
                sift_tbl_vm_lease_open(rel);
                let ex = dml_tid_refill(self.rel, p, nd.max(SIFT_TBL_VBLOCK_BULK_RESERVE.min(nd * 2)), nd)?;
                if ex {
                    return Err(vblocks_exhausted_err(self.rel));
                }
            } else if left < nr {
                p.ensure_nrows = nr;
                p.ensure_epoch = ep;
            }
            Ok(())
        }
    }
}
pub unsafe fn dml_publish_staged_try(
    rel: &HostRel,
    store: &crate::types::CSiftF2Store,
    tid: u64,
    by_p: *const CStageBy,
    tok: u32,
) -> Result<(), sift_host::SiftError> {
    let (x, by) = unsafe { (&*tbl_extra(store), &*by_p.cast::<CStageBy>()) };
    let ok = if tok != 0 {
        unsafe { sift_tbl_rowlock_set_staged(rel.as_ptr(), tid, tok) }
    } else if x.has_unique {
        unsafe { sift_tbl_rowlock_set_staged_range(rel.as_ptr(), tid, tid, by.xid, by.sub) }
    } else {
        true
    };
    if !ok || x.has_exclusion {
        unsafe { sift_r3_stage_flush(rel.as_ptr()) }?;
    }
    Ok(())
}
pub unsafe fn dml_finish_bulk_try(rel: &HostRel) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_stage_flush_with_deletes(rel.as_ptr())?;
        sift_r3_stage_discard(rel.as_ptr())?;
        let s = store_open_impl(rel.as_ptr())?;
        if (*tbl_extra(&*s)).has_unique {
            sift_tbl_rowlock_staged_written(rel.as_ptr());
        }
        Ok(())
    }
}
pub unsafe fn dml_bulk_begin_try(b_p: *mut CSiftTblF2Bulk, rel: &HostRel) -> Result<(), sift_host::SiftError> {
    let s = store_open_impl(rel.as_ptr())?;
    let mut ts = ptr::null_mut();
    unsafe { crate::leaf::dml::bi_stage_bulk_try(rel, s, &mut ts) }?;
    unsafe {
        *b_p.cast::<CSiftTblF2Bulk>() = CSiftTblF2Bulk { rel: rel.as_ptr(), store: s, stage: ts, nrows: 0 };
    }
    Ok(())
}
pub unsafe fn dml_bulk_end_try(b_p: *mut CSiftTblF2Bulk) -> Result<(), sift_host::SiftError> {
    let rel = unsafe { (*b_p.cast::<CSiftTblF2Bulk>()).rel };
    unsafe { sift_r3_stage_flush_with_deletes(rel) }?;
    unsafe { sift_r3_stage_discard(rel) }?;
    Ok(())
}
fn dml_stage_ver(
    rel: &HostRel,
    s: &crate::types::CSiftF2Store,
    sl: &sift_abi::HostSlot,
    xm: u32,
    cm: u32,
    key: &mut [u8; SIFT_BOUND_BYTES],
) -> Result<u64, SiftError> {
    let rel_p = rel.as_ptr();
    let store_p = ptr::from_ref(s).cast_mut();
    let ncols = s.ncols.max(1) as usize;
    let mut cells = vec![<CSiftCell as FromZeros>::new_zeroed(); ncols];
    let mut elems = if s.has_groups { vec![ptr::null_mut::<CSiftCell>(); ncols] } else { Vec::new() };
    let (vals, nulls) = slot_get_all_attrs(sl)?;
    let store_ref = unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(store_p) }
        .ok_or_else(|| SiftError::invariant("missing TID store"))?;
    let tid = unsafe { TidAllocator::new(rel, store_ref)? }.next()?;
    let pk = tid.to_u64();
    let by = stage_by(xm, cm)?;
    let add_res = (|| -> Result<(), SiftError> {
        unsafe {
            sift_f2_store_pack_row(
                rel_p,
                store_p,
                s.row_cx,
                ptr::from_ref(&tid).cast(),
                vals.cast(),
                nulls.cast(),
                true,
                cells.as_mut_ptr(),
                if elems.is_empty() { ptr::null_mut() } else { elems.as_mut_ptr() },
                key.as_mut_ptr(),
            );
        }
        let mut ts = ptr::null_mut();
        unsafe { sift_r3_stage_get(rel_p, ptr::from_ref(&s.spec).cast(), &mut ts) }?;
        let ep = if elems.is_empty() { ptr::null() } else { elems.as_ptr().cast() };
        unsafe { crate::leaf::stage_add_packed(&*rel_p, ts, key.as_ptr(), pk, by, cells.as_ptr().cast(), ep) }
    })();
    unsafe { pg_mcxt_reset(s.row_cx) };
    add_res?;
    crate::leaf::set_slot_tid_for_rel(sl, rel, pk)?;
    Ok(pk)
}
fn dml_key_slot(
    s: &crate::types::CSiftF2Store,
    sl: &sift_abi::HostSlot,
    tid: u64,
    key: &mut [u8; SIFT_BOUND_BYTES],
) -> Result<(), SiftError> {
    let nk = (s.spec.nsort.max(0) as usize).min(SIFT_BOUND_COMPS);
    let mut cells = vec![<CSiftCell as FromZeros>::new_zeroed(); s.ncols.max(1) as usize];
    let (columns, attrs) = unsafe {
        (
            sift_pg_base::guard::opt_slice(s.spec.sort_cols, nk),
            sift_pg_base::guard::opt_slice(s.leaf_attno, cells.len()),
        )
    };
    for &column in columns {
        let lf = usize::from(column);
        let a = c_int::from(attrs[lf]);
        let (d, isn) = unsafe { crate::leaf::slot_fetch::sl_getattr_single_try(sl, a) }?;
        cells[lf].isnull = isn;
        if !isn {
            unsafe { cell_of_datum(None, s, Some(sl), a as u32, d, &mut cells[lf]) }?;
        }
    }
    *key = row_key(&s.spec, &cells, Some(tid))?;
    Ok(())
}
fn dml_cc_fails(rel: &HostRel, tid: &CItemPointerData, cc: &sift_abi::HostSnap) -> Result<bool, SiftError> {
    if !snap_is_mvcc(cc) {
        return Ok(false);
    }
    let sl = make_single_slot(rel, false)?;
    let pk = ((u64::from(tid.bi_hi) << 16 | u64::from(tid.bi_lo)) << 16) | u64::from(tid.ip_posid);
    let r = unsafe { sift_rs_tbl_f2_tuple_fetch_row_version(rel, pk, cc, &*sl) };
    let _ = c_op(11, &mut CSiftF2PgIo { p1: sl.cast(), ..Default::default() });
    Ok(!r?)
}
struct RowScopeGuard {
    mcxt: Option<sift_pg_base::pg::PgMcxtGuard>,
    cx: *mut sift_abi::HostMemCtx,
}
impl RowScopeGuard {
    fn enter(name: &'static core::ffi::CStr) -> Result<Self, SiftError> {
        let cur = unsafe { &*sift_r3_mcxt_current() };
        let cx = crate::leaf::alloc_mcxt(cur, name)?;
        let mcxt = Some(unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) });
        Ok(Self { mcxt, cx: cx.cast() })
    }
}
impl Drop for RowScopeGuard {
    fn drop(&mut self) {
        self.mcxt = None;
        unsafe {
            pg_mcxt_delete(self.cx);
        }
    }
}
pub unsafe fn dml_tuple_insert_try(
    rel: &HostRel,
    sl: &sift_abi::HostSlot,
    cid: u32,
    opts: c_int,
) -> Result<(), sift_host::SiftError> {
    let s = store_open_impl(rel.as_ptr())?;
    let mut k = [0u8; SIFT_BOUND_BYTES];
    let fr = (opts & TABLE_INSERT_FROZEN) != 0;
    crate::leaf::ser_insert_check(rel)?;
    let (cur_x, _, _) = cur_xid_sub_trigs(None)?;
    let t =
        dml_stage_ver(rel, unsafe { &*s }, sl, if fr { FROZEN_XID } else { cur_x }, if fr { 0 } else { cid }, &mut k)?;
    let by = stage_by(cur_x, 0)?;
    unsafe { crate::leaf::dml::dml_publish_staged_try(rel, &*s, t, ptr::from_ref(&by).cast(), 0) }?;
    if unsafe { sift_tbl_check_publication(rel.as_ptr()) } {
        tbl_log_key(rel, RowChange::Insert(sl))?;
    }
    pgstat_count_insert(rel, 1)?;
    Ok(())
}
pub unsafe fn dml_multi_insert_try(
    rel: &HostRel,
    slots: &[&sift_abi::HostSlot],
    cid: u32,
    opts: c_int,
) -> Result<(), SiftError> {
    let s = store_open_impl(rel.as_ptr())?;
    let n = slots.len() as c_int;
    let pub_on = unsafe { sift_tbl_check_publication(rel.as_ptr()) };
    let fr = (opts & TABLE_INSERT_FROZEN) != 0;
    let (cur_x, cur_sub, has_tr) = cur_xid_sub_trigs(Some(rel))?;
    crate::leaf::ser_insert_check(rel)?;
    if sift_batch_route(n, pub_on, has_tr) == SIFT_BATCH_DIRECT {
        unsafe { crate::leaf::dml::bi_bulk_insert_try(rel, s, slots, cid, fr) }?;
        let x = unsafe { &*tbl_extra(&*s) };
        if x.has_exclusion {
            unsafe { sift_r3_stage_flush(rel.as_ptr()) }?;
        }
        if x.has_unique {
            if unsafe { sift_stage_rows(rel.as_ptr()) } == 0 {
                unsafe { sift_tbl_rowlock_staged_written(rel.as_ptr()) };
            } else {
                let ts: Vec<_> = slots.iter().copied().map(sift_f2_pg_slot_tid).collect();
                let mut lo = vec![0u64; slots.len()];
                let mut hi = vec![0u64; slots.len()];
                let nr = sift_rs_f2_dml_coalesce_tids(&ts, n, &mut lo, &mut hi);
                for i in 0..nr.max(0) as usize {
                    if !unsafe { sift_tbl_rowlock_set_staged_range(rel.as_ptr(), lo[i], hi[i], cur_x, cur_sub) } {
                        unsafe { sift_r3_stage_flush(rel.as_ptr()) }?;
                        unsafe { sift_tbl_rowlock_staged_written(rel.as_ptr()) };
                        break;
                    }
                }
            }
        }
    } else {
        let by0 = stage_by(cur_x, 0)?;
        for &slot in slots {
            let mut k = [0u8; SIFT_BOUND_BYTES];
            let t = dml_stage_ver(
                rel,
                unsafe { &*s },
                slot,
                if fr { FROZEN_XID } else { cur_x },
                if fr { 0 } else { cid },
                &mut k,
            )?;
            unsafe { crate::leaf::dml::dml_publish_staged_try(rel, &*s, t, ptr::from_ref(&by0).cast(), 0) }?;
            if pub_on {
                tbl_log_key(rel, RowChange::Insert(slot))?;
            }
            crate::leaf::check_interrupts()?;
        }
    }
    pgstat_count_insert(rel, n as u64)?;
    Ok(())
}
