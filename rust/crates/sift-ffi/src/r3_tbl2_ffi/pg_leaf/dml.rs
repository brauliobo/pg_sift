//! Direct Rust replacement for `src/host_pg/table_f2_dml_pg.c`.

#[path = "dml_ops.rs"]
mod ops;
pub(crate) use ops::*;

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::agg::SIFT_CELL_STR;
use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, SIFT_PART_EXT_SLAB};
use sift_abi::pg::FROZEN_XID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shm::RelFileLocator;

use crate::c_host::sift_host_alloc;
use crate::f2_storage::store::types::CSiftCell;
use crate::f2_storage::store::{sift_f2_store_pack_row, store_open_impl};
use crate::f2d_storage_ffi::abi_structs::CSiftF2Store;
use crate::f2d_storage_ffi::f2_root_ffi::{
    sift_batch_flush_rows, sift_batch_route, sift_batch_row_bytes, sift_batch_vblocks,
};
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate::CSiftF2Loc;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::sift_f2s3_chk_mcxt_create_try;
use crate::f2d_storage_ffi::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::ffi_guard;
use crate::flip4_table_f2::lock_api::{
    sift_tbl_rowlock_spec_done, sift_tbl_rowlock_staged_flushed, sift_tbl_rowlock_staged_written,
};
use crate::flip4_table_f2::tbl_wal::sift_tbl_check_publication;
use crate::flip4_table_f2::vm_clear_orphan::{
    sift_tbl_vm_clear, sift_tbl_vm_clear_ranges, sift_tbl_vm_orphan_note,
};
use crate::flip4_table_f2::vm_recycle::{
    CSiftVmClearRange, sift_tbl_vm_recycle_confirm, sift_tbl_vm_recycle_pop,
};
use crate::guard::host_try;
use crate::r3_core_ffi::dispatch::{sift_subxact_callback, sift_xact_callback};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::l0_ffi::CStageBy;
use crate::r3_f2_gp_ffi::l0_ffi::l0_api::sift_l0_slab_flush;
use crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::{
    sift_r3_stage_add, sift_r3_stage_add_batch, sift_r3_stage_cancel_tid, sift_r3_stage_delete,
    sift_r3_stage_delete_spec_abort, sift_r3_stage_delete_update, sift_r3_stage_discard,
    sift_r3_stage_flush, sift_r3_stage_flush_with_deletes, sift_r3_stage_get,
    sift_stage_bulk_budget, sift_stage_peek, sift_stage_rows, sift_stage_set_bulk,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::sift_r3_row_key;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset};
use crate::r3_tbl2_ffi::INVALID_BLOCK_NUMBER;
use crate::r3_tbl2_ffi::cd_io::{sift_rs_col_delta_plan, sift_rs_col_delta_stage_plan};
use crate::r3_tbl2_ffi::lock_row::{
    sift_tbl_f2_lock_for_modify, sift_tbl_f2_record_delete, sift_tbl_f2_record_update,
};
use crate::r3_tbl2_ffi::lock_tier1::{
    sift_tbl_rowlock_is_escalated, sift_tbl_rowlock_mark_col_delta, sift_tbl_rowlock_set_staged,
    sift_tbl_rowlock_set_staged_range,
};
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PgIo, CSiftTblTidPool, SIFT_TBL_ROWS_PER_VBLOCK, c_op, d_op, hold_gbuf_try,
    sift_f2_pg_gate, sift_f2_pg_gc_op_try, sift_f2_pg_rel_info, sift_f2_pg_ser_op_try,
    sift_f2_pg_slot_tid, tbl_extra,
};
use crate::r3_tbl2_ffi::tbl_dml::{
    sift_rs_dml_tid_exit, sift_rs_dml_tid_subxact_end, sift_rs_dml_tid_xact_end,
    sift_rs_tbl_f2_bulk_insert, sift_rs_tbl_f2_publish_staged, sift_rs_tbl_f2_stage_bulk,
    sift_rs_tbl_f2_tid_ensure, sift_rs_tbl_f2_tid_next,
};
use crate::r3_tbl2_ffi::tbl_f2_engines::sift_rs_f2_dml_coalesce_tids;
use crate::r3_tbl2_ffi::tbl_gcache_fb::sift_rs_f2_locate_cached_read;
use crate::r3_tbl2_ffi::tbl_slot_fetch::{
    sift_rs_f2_slot_getattr_single, sift_rs_tbl_f2_store_locked_row,
    sift_rs_tbl_f2_tuple_fetch_row_version,
};
use crate::tbc_rest_ffi::tbl_vm_lease::{
    sift_tbl_vm_active, sift_tbl_vm_idle_leases, sift_tbl_vm_lease_open, sift_tbl_vm_lease_set,
    sift_tbl_vm_lease_wake,
};

const SIFT_BULK_PACK_ROWS: usize = 64;
const SIFT_TBL_VBLOCK_FIRST_RESERVE: u32 = 1;
const SIFT_TBL_VBLOCK_RESERVE: u32 = 1024;
const SIFT_TBL_VBLOCK_BULK_RESERVE: u64 = 8192;
const SIFT_F2_GATE_BULK_INSERT: c_int = 17;
const SIFT_F2_GATE_LOCKED_FETCH: c_int = 33;
const SIFT_BATCH_DIRECT: c_int = 0;
const SIFT_CD_OK: c_int = 0;
const TABLE_INSERT_FROZEN: c_int = 0x0002;
const SIFT_TBL_OP_INSERT: u32 = 0;
const SIFT_TBL_OP_DELETE: u32 = 2;
const SIFT_TBL_OP_UPDATE: u32 = 1;
const TM_OK: c_int = 0;
const TM_UPDATED: c_int = 3;
const TM_DELETED: c_int = 4;
const LOCK_TUPLE_NO_KEY_EXCLUSIVE: c_int = 2;
const LOCK_TUPLE_EXCLUSIVE: c_int = 3;
const TU_NONE: c_int = 0;
const TU_ALL: c_int = 1;
const TU_SUMMARIZING: c_int = 2;
const FIRST_LOW_INVALID_ATT: c_int = -7;
const SIFT_MOVED_PARTITIONS_TID: u64 = 0xFFFF_FFFF_FFFD;

use crate::r3_tbl2_ffi::pg_leaf::slot_fetch::sift_f2_slot_mark_written;

unsafe extern "C" {
    fn sift_shm_register_before_exit(cb: extern "C" fn(c_int, usize), arg: usize);
    fn sift_f2_gbuf_unhold(gb: *mut c_void);
}

#[repr(C)]
struct CSiftTblBulkState {
    cells: *mut CSiftCell,
    keys: *mut [u8; SIFT_BOUND_BYTES],
    tids: *mut u64,
    elem: *mut *mut CSiftCell,
    batch_cx: *mut c_void,
    row_bytes: u64,
}

#[repr(C)]
struct CSiftTblF2Bulk {
    rel: *mut c_void,
    store: *mut CSiftF2Store,
    stage: *mut c_void,
    nrows: u64,
}

use crate::r3_tbl2_ffi::pg_leaf::cd_exec::CSiftColDeltaPlan;

pub(crate) unsafe fn dml_rel_ctx(
    rel: *mut c_void,
    relid: *mut u32,
    sub: *mut u32,
    is_temp: *mut bool,
    vm_rmgr: *mut bool,
) {
    let mut flags = 0u8;
    unsafe { sift_f2_pg_rel_info(rel, ptr::null_mut(), relid, ptr::null_mut(), &mut flags) };
    let mut io = CSiftF2PgIo::default();
    let _ = d_op(3, &mut io);
    unsafe {
        *sub = io.b;
        *is_temp = (flags & 1) != 0;
        *vm_rmgr = (flags & (1 << 5)) != 0;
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

pub(crate) unsafe fn dml_register_tid_cbs() {
    unsafe {
        sift_xact_callback(Some(dml_xact_cb), ptr::null_mut());
        sift_subxact_callback(Some(dml_sub_cb), ptr::null_mut());
        sift_shm_register_before_exit(dml_exit_cb, 0);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_tid_reset(s: *mut c_void) {
    unsafe { (*tbl_extra(s)).pool = zeroed() };
}

fn bi_rbytes(s: &CSiftF2Store) -> u64 {
    let mut ns = 0i32;
    for c in 0..s.ncols.max(0) as usize {
        if unsafe { *s.kinds.add(c) } == SIFT_CELL_STR as i32 {
            ns += 1;
        }
    }
    unsafe { sift_batch_row_bytes(s.ncols, ns, 24) }
}

fn cur_xid_sub(rel: *mut c_void) -> Result<(u32, u32, bool), SiftError> {
    let mut io = CSiftF2PgIo {
        p0: rel,
        ..Default::default()
    };
    d_op(3, &mut io)?;
    Ok((io.a, io.b, io.b0))
}

fn stage_by(xid: u32, cid: u32) -> Result<CStageBy, SiftError> {
    let (_, sub, _) = cur_xid_sub(ptr::null_mut())?;
    Ok(CStageBy {
        xid,
        cid,
        sub,
        provisional: false,
        unchanged: false,
        _pad: [0; 2],
        row_bounds: ptr::null(),
    })
}

fn alloc_cx(cx: *mut c_void, bytes: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let p = unsafe { sift_host_alloc(cx.cast(), ptr::null_mut(), bytes.max(1), 8, zero, &mut eb) };
    if p.is_null() {
        return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(p)
}

pub(crate) unsafe fn bi_stage_bulk_try(
    rel: *mut c_void,
    store_p: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = unsafe { &*store_p.cast::<CSiftF2Store>() };
        let mut ts = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_r3_stage_get(rel, ptr::from_ref(&s.spec).cast(), &mut ts, eb)
        })?;
        let b = unsafe { sift_stage_bulk_budget() };
        let rows = unsafe { sift_batch_flush_rows(b, bi_rbytes(s)) };
        unsafe {
            sift_stage_set_bulk(ts, rows, b);
            *out = ts;
        }
        Ok(())
    })
}

pub(crate) unsafe fn bi_bulk_insert_try(
    rel: *mut c_void,
    store_p: *mut c_void,
    slots: *mut *mut c_void,
    n: c_int,
    cid: u32,
    fr: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = unsafe { &mut *store_p.cast::<CSiftF2Store>() };
        let x = unsafe { &mut *tbl_extra(store_p) };
        if x.bulk.is_null() {
            let cx = s.cx.cast();
            let ncols = s.ncols.max(1) as usize;
            let b_raw = alloc_cx(cx, size_of::<CSiftTblBulkState>(), true)?;
            let b = unsafe { &mut *b_raw.cast::<CSiftTblBulkState>() };
            b.cells = alloc_cx(
                cx,
                size_of::<CSiftCell>() * ncols * SIFT_BULK_PACK_ROWS,
                false,
            )?
            .cast();
            b.keys = alloc_cx(cx, SIFT_BOUND_BYTES * SIFT_BULK_PACK_ROWS, false)?.cast();
            b.tids = alloc_cx(cx, 8 * SIFT_BULK_PACK_ROWS, false)?.cast();
            b.elem = if s.has_groups {
                alloc_cx(
                    cx,
                    size_of::<*mut CSiftCell>() * ncols * SIFT_BULK_PACK_ROWS,
                    false,
                )?
                .cast()
            } else {
                ptr::null_mut()
            };
            let old = unsafe { sift_r3_mcxt_switch(cx) };
            let mut bcx = ptr::null_mut();
            let r = host_try(|eb| unsafe {
                sift_f2s3_chk_mcxt_create_try(
                    c"sift cache bulk insert batch".as_ptr(),
                    &mut bcx,
                    eb,
                )
            });
            unsafe { sift_r3_mcxt_switch(old) };
            r?;
            b.batch_cx = bcx;
            b.row_bytes = bi_rbytes(s);
            x.bulk = b_raw;
        }
        let b = unsafe { &mut *x.bulk.cast::<CSiftTblBulkState>() };
        let mut ts = ptr::null_mut();
        host_try(|eb| unsafe { sift_rs_tbl_f2_stage_bulk(rel, store_p, &mut ts, eb) })?;
        let (cur_x, _, _) = cur_xid_sub(ptr::null_mut())?;
        let xid = if fr { FROZEN_XID } else { cur_x };
        let by = stage_by(xid, if fr { 0 } else { cid })?;
        let (mut rid, mut sub, mut is_temp, mut vm_rmgr) = (0u32, 0u32, false, false);
        unsafe { dml_rel_ctx(rel, &mut rid, &mut sub, &mut is_temp, &mut vm_rmgr) };
        host_try(|eb| unsafe {
            sift_rs_tbl_f2_tid_ensure(rel, rid, sub, is_temp, vm_rmgr, store_p, n as u64, eb)
        })?;
        let run_res = (|| -> Result<(), SiftError> {
            let mut from = 0usize;
            let total = n.max(0) as usize;
            let ncols = s.ncols.max(0) as usize;
            while from < total {
                let cnt = (total - from).min(SIFT_BULK_PACK_ROWS);
                for i in 0..cnt {
                    let slot = unsafe { *slots.add(from + i) };
                    let mut sa = CSiftF2PgIo {
                        p1: slot,
                        ..Default::default()
                    };
                    d_op(1, &mut sa)?;
                    let (packed, tid) = crate::r3_tbl2_ffi::pg_leaf::tid_next_packed(
                        rel, rid, sub, is_temp, vm_rmgr, store_p,
                    )?;
                    unsafe {
                        sift_f2_store_pack_row(
                            rel,
                            store_p.cast(),
                            b.batch_cx.cast(),
                            ptr::from_ref(&tid).cast(),
                            sa.p2.cast(),
                            sa.p3.cast(),
                            true,
                            b.cells.add(i * ncols),
                            if b.elem.is_null() {
                                ptr::null_mut()
                            } else {
                                b.elem.add(i * ncols)
                            },
                            (*b.keys.add(i)).as_mut_ptr(),
                        );
                        *b.tids.add(i) = packed;
                    }
                    d_op(
                        2,
                        &mut CSiftF2PgIo {
                            p1: slot,
                            u0: packed,
                            a: rid,
                            ..Default::default()
                        },
                    )?;
                }
                host_try(|eb| unsafe {
                    sift_r3_stage_add_batch(
                        rel,
                        ts,
                        cnt as c_int,
                        b.keys.cast(),
                        b.tids,
                        by,
                        b.cells.cast(),
                        b.elem.cast(),
                        eb,
                    )
                })?;
                unsafe {
                    pg_mcxt_reset(b.batch_cx);
                    sift_f2_pg_gate(SIFT_F2_GATE_BULK_INSERT);
                }
                host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
                from += cnt;
            }
            Ok(())
        })();
        unsafe { pg_mcxt_reset(b.batch_cx) };
        run_res
    })
}

fn dml_tid_refill(
    rel: *mut c_void,
    p: &mut CSiftTblTidPool,
    vb: u64,
    mn: u64,
) -> Result<bool, SiftError> {
    let mut cloc = CRelFileLocator::default();
    unsafe {
        sift_f2_pg_rel_info(
            rel,
            &mut cloc,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    let sloc = RelFileLocator {
        spc_oid: cloc.spc_oid,
        db_oid: cloc.db_oid,
        rel_number: cloc.rel_number,
    };
    let (mut got, mut tok) = (0u64, 0u64);
    let rec = unsafe { sift_tbl_vm_recycle_pop(rel, vb, mn, &mut got, &mut tok) };
    if rec != INVALID_BLOCK_NUMBER && got >= mn {
        if unsafe { sift_tbl_vm_active(rel) } {
            let mut r = CSiftVmClearRange {
                lo: rec,
                hi: rec + got as u32 - 1,
            };
            unsafe { sift_tbl_vm_clear_ranges(rel, &mut r, 1) };
        }
        p.next_vblock = u64::from(rec);
        p.end_vblock = u64::from(rec) + got;
        p.next_off = 1;
        unsafe {
            sift_tbl_vm_lease_set(rel, p.next_vblock);
            sift_tbl_vm_recycle_confirm(&sloc, tok);
        }
        return Ok(false);
    }
    if tok != 0 {
        unsafe { sift_tbl_vm_recycle_confirm(&sloc, tok) };
    }
    let mut io = CSiftF2PgIo {
        p0: rel,
        u0: vb,
        u1: mn,
        ..Default::default()
    };
    d_op(5, &mut io)?;
    if io.b0 {
        return Ok(true);
    }
    p.next_vblock = io.u2;
    p.end_vblock = io.u2 + io.u1;
    p.next_off = 1;
    unsafe { sift_tbl_vm_lease_set(rel, p.next_vblock) };
    Ok(false)
}

pub(crate) unsafe fn dml_tid_next_try(
    rel: *mut c_void,
    store: *mut c_void,
    tid_p: *mut c_void,
    ep: u64,
    exh: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let p = unsafe { &mut (*tbl_extra(store)).pool };
        unsafe { *exh = false };
        if sift_tbl_vm_idle_leases.load(Ordering::Relaxed) > 0 {
            unsafe { sift_tbl_vm_lease_wake(rel, store) };
        }
        if p.next_vblock >= p.end_vblock {
            unsafe { sift_tbl_vm_lease_open(rel) };
            let exhausted = if p.ensure_nrows > 0 && p.ensure_epoch == ep {
                let nd = unsafe { sift_batch_vblocks(p.ensure_nrows, 1) };
                p.ensure_nrows = 0;
                dml_tid_refill(rel, p, nd.max(SIFT_TBL_VBLOCK_BULK_RESERVE.min(nd * 2)), nd)?
            } else {
                p.ensure_nrows = 0;
                p.refill_vblocks = (p.refill_vblocks.saturating_mul(4))
                    .max(SIFT_TBL_VBLOCK_FIRST_RESERVE)
                    .min(SIFT_TBL_VBLOCK_RESERVE);
                dml_tid_refill(rel, p, u64::from(p.refill_vblocks), 1)?
            };
            unsafe { *exh = exhausted };
        }
        if !unsafe { *exh } {
            if p.ensure_nrows > 0 {
                p.ensure_nrows -= 1;
            }
            let blk = p.next_vblock as u32;
            unsafe {
                *tid_p.cast::<CItemPointerData>() = CItemPointerData {
                    bi_hi: (blk >> 16) as u16,
                    bi_lo: blk as u16,
                    ip_posid: p.next_off,
                };
            }
            p.next_off += 1;
            if u32::from(p.next_off) > SIFT_TBL_ROWS_PER_VBLOCK {
                p.next_vblock += 1;
                p.next_off = 1;
            }
        }
        Ok(())
    })
}

pub(crate) unsafe fn dml_tid_ensure_try(
    rel: *mut c_void,
    store: *mut c_void,
    nr: u64,
    ep: u64,
    exh: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let p = unsafe { &mut (*tbl_extra(store)).pool };
        unsafe { *exh = false };
        if sift_tbl_vm_idle_leases.load(Ordering::Relaxed) > 0 {
            unsafe { sift_tbl_vm_lease_wake(rel, store) };
        }
        let left = if p.end_vblock > p.next_vblock {
            (p.end_vblock - p.next_vblock) * u64::from(SIFT_TBL_ROWS_PER_VBLOCK)
                - u64::from(p.next_off.saturating_sub(1))
        } else {
            0
        };
        p.ensure_nrows = 0;
        if left == 0 && nr > 0 {
            let nd = unsafe { sift_batch_vblocks(nr, 1) };
            unsafe { sift_tbl_vm_lease_open(rel) };
            let ex = dml_tid_refill(rel, p, nd.max(SIFT_TBL_VBLOCK_BULK_RESERVE.min(nd * 2)), nd)?;
            unsafe { *exh = ex };
        } else if left < nr {
            p.ensure_nrows = nr;
            p.ensure_epoch = ep;
        }
        Ok(())
    })
}

pub(crate) unsafe fn dml_publish_staged_try(
    rel: *mut c_void,
    store: *mut c_void,
    tid: u64,
    by_p: *const c_void,
    tok: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let x = unsafe { &*tbl_extra(store) };
        let by = unsafe { &*by_p.cast::<CStageBy>() };
        let ok = if tok != 0 {
            unsafe { sift_tbl_rowlock_set_staged(rel, tid, tok) }
        } else if x.has_unique {
            unsafe { sift_tbl_rowlock_set_staged_range(rel, tid, tid, by.xid, by.sub) }
        } else {
            true
        };
        if !ok || x.has_exclusion {
            host_try(|eb| unsafe { sift_r3_stage_flush(rel, eb) })?;
        }
        Ok(())
    })
}

pub(crate) unsafe fn dml_finish_bulk_try(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        host_try(|eb| unsafe { sift_r3_stage_flush_with_deletes(rel, eb) })?;
        host_try(|eb| unsafe { sift_r3_stage_discard(rel, eb) })?;
        let s = store_open_impl(rel)?;
        if unsafe { (*tbl_extra(s.cast())).has_unique } {
            unsafe { sift_tbl_rowlock_staged_written(rel) };
        }
        Ok(())
    })
}

pub(crate) unsafe fn dml_bulk_begin_try(
    b_p: *mut c_void,
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = store_open_impl(rel)?;
        let mut ts = ptr::null_mut();
        host_try(|eb| unsafe { sift_rs_tbl_f2_stage_bulk(rel, s.cast(), &mut ts, eb) })?;
        unsafe {
            *b_p.cast::<CSiftTblF2Bulk>() = CSiftTblF2Bulk {
                rel,
                store: s,
                stage: ts,
                nrows: 0,
            };
        }
        Ok(())
    })
}

pub(crate) unsafe fn dml_bulk_end_try(b_p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        let rel = unsafe { (*b_p.cast::<CSiftTblF2Bulk>()).rel };
        host_try(|eb| unsafe { sift_r3_stage_flush_with_deletes(rel, eb) })?;
        host_try(|eb| unsafe { sift_r3_stage_discard(rel, eb) })?;
        Ok(())
    })
}

fn dml_stage_ver(
    rel: *mut c_void,
    store_p: *mut c_void,
    sl: *mut c_void,
    xm: u32,
    cm: u32,
    key: &mut [u8; SIFT_BOUND_BYTES],
) -> Result<u64, SiftError> {
    let s = unsafe { &*store_p.cast::<CSiftF2Store>() };
    let ncols = s.ncols.max(1) as usize;
    let mut cells = vec![unsafe { zeroed::<CSiftCell>() }; ncols];
    let mut elems = if s.has_groups {
        vec![ptr::null_mut::<CSiftCell>(); ncols]
    } else {
        Vec::new()
    };
    let mut sa = CSiftF2PgIo {
        p1: sl,
        ..Default::default()
    };
    d_op(1, &mut sa)?;
    let (mut rid, mut sub, mut is_temp, mut vm_rmgr) = (0u32, 0u32, false, false);
    unsafe { dml_rel_ctx(rel, &mut rid, &mut sub, &mut is_temp, &mut vm_rmgr) };
    let (pk, tid) =
        crate::r3_tbl2_ffi::pg_leaf::tid_next_packed(rel, rid, sub, is_temp, vm_rmgr, store_p)?;
    let by = stage_by(xm, cm)?;
    let add_res = (|| -> Result<(), SiftError> {
        unsafe {
            sift_f2_store_pack_row(
                rel,
                store_p.cast(),
                s.row_cx.cast(),
                ptr::from_ref(&tid).cast(),
                sa.p2.cast(),
                sa.p3.cast(),
                true,
                cells.as_mut_ptr(),
                if elems.is_empty() {
                    ptr::null_mut()
                } else {
                    elems.as_mut_ptr()
                },
                key.as_mut_ptr(),
            );
        }
        let mut ts = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_r3_stage_get(rel, ptr::from_ref(&s.spec).cast(), &mut ts, eb)
        })?;
        let ep = if elems.is_empty() {
            ptr::null()
        } else {
            elems.as_ptr().cast()
        };
        crate::r3_tbl2_ffi::pg_leaf::stage_add_packed(
            rel,
            ts,
            key.as_ptr(),
            pk,
            by,
            cells.as_ptr().cast(),
            ep,
        )
    })();
    unsafe { pg_mcxt_reset(s.row_cx.cast()) };
    add_res?;
    crate::r3_tbl2_ffi::pg_leaf::set_slot_tid_for_rel(sl, rel, pk)?;
    Ok(pk)
}

fn dml_key_slot(
    store_p: *const c_void,
    sl: *mut c_void,
    tid: u64,
    key: &mut [u8; SIFT_BOUND_BYTES],
) -> Result<(), SiftError> {
    let s = unsafe { &*store_p.cast::<CSiftF2Store>() };
    let nk = (s.spec.nsort.max(0) as usize).min(SIFT_BOUND_COMPS);
    let mut cells = vec![unsafe { zeroed::<CSiftCell>() }; s.ncols.max(1) as usize];
    for k in 0..nk {
        let lf = usize::from(unsafe { *s.spec.sort_cols.add(k) });
        let a = c_int::from(unsafe { *s.leaf_attno.add(lf) });
        let mut isn = false;
        let mut d = 0usize;
        host_try(|eb| unsafe { sift_rs_f2_slot_getattr_single(sl, a, &mut isn, &mut d, eb) })?;
        cells[lf].isnull = isn;
        if !isn {
            d_op(
                10,
                &mut CSiftF2PgIo {
                    p1: sl,
                    p2: ptr::from_mut(&mut cells[lf]).cast(),
                    cp0: store_p,
                    a: a as u32,
                    u0: d as u64,
                    ..Default::default()
                },
            )?;
        }
    }
    let sp = ptr::from_ref(&s.spec).cast();
    host_try(|eb| unsafe {
        sift_r3_row_key(sp, cells.as_ptr().cast(), tid, true, key.as_mut_ptr(), eb)
    })
}

fn dml_cc_fails(rel: *mut c_void, tid: *mut c_void, cc: *mut c_void) -> Result<bool, SiftError> {
    let mut mv = CSiftF2PgIo {
        p1: cc,
        ..Default::default()
    };
    d_op(12, &mut mv)?;
    if !mv.b0 {
        return Ok(false);
    }
    let mut sl_io = CSiftF2PgIo {
        p0: rel,
        b0: false,
        ..Default::default()
    };
    d_op(7, &mut sl_io)?;
    let ip = unsafe { *tid.cast::<CItemPointerData>() };
    let pk = ((u64::from(ip.bi_hi) << 16 | u64::from(ip.bi_lo)) << 16) | u64::from(ip.ip_posid);
    let mut ok = false;
    let r = host_try(|eb| unsafe {
        sift_rs_tbl_f2_tuple_fetch_row_version(rel, pk, cc, sl_io.p1, &mut ok, eb)
    });
    let _ = c_op(
        11,
        &mut CSiftF2PgIo {
            p1: sl_io.p1,
            ..Default::default()
        },
    );
    r?;
    Ok(!ok)
}

struct RowScopeGuard {
    caller: *mut c_void,
    cx: *mut c_void,
}
impl RowScopeGuard {
    fn enter(name: &'static core::ffi::CStr) -> Result<Self, SiftError> {
        let cur = unsafe { sift_r3_mcxt_current() };
        let cx = crate::r3_tbl2_ffi::pg_leaf::alloc_mcxt_small(cur, name)?;
        let caller = unsafe { sift_r3_mcxt_switch(cx) };
        Ok(Self { caller, cx })
    }
}
impl Drop for RowScopeGuard {
    fn drop(&mut self) {
        unsafe {
            sift_r3_mcxt_switch(self.caller);
            pg_mcxt_delete(self.cx);
        }
    }
}

pub(crate) unsafe fn dml_tuple_insert_try(
    rel: *mut c_void,
    sl: *mut c_void,
    cid: u32,
    opts: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = store_open_impl(rel)?;
        let mut k = [0u8; SIFT_BOUND_BYTES];
        let fr = (opts & TABLE_INSERT_FROZEN) != 0;
        crate::r3_tbl2_ffi::pg_leaf::ser_insert_check(rel)?;
        let (cur_x, _, _) = cur_xid_sub(ptr::null_mut())?;
        let t = dml_stage_ver(
            rel,
            s.cast(),
            sl,
            if fr { FROZEN_XID } else { cur_x },
            if fr { 0 } else { cid },
            &mut k,
        )?;
        let by = stage_by(cur_x, 0)?;
        host_try(|eb| unsafe {
            sift_rs_tbl_f2_publish_staged(rel, s.cast(), t, ptr::from_ref(&by).cast(), 0, eb)
        })?;
        if unsafe { sift_tbl_check_publication(rel) } {
            d_op(
                6,
                &mut CSiftF2PgIo {
                    p0: rel,
                    p1: sl,
                    a: SIFT_TBL_OP_INSERT,
                    ..Default::default()
                },
            )?;
        }
        d_op(
            4,
            &mut CSiftF2PgIo {
                p0: rel,
                a: 0,
                u0: 1,
                ..Default::default()
            },
        )?;
        Ok(())
    })
}

pub(crate) unsafe fn dml_multi_insert_try(
    rel: *mut c_void,
    sl: *mut *mut c_void,
    n: c_int,
    cid: u32,
    opts: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = store_open_impl(rel)?;
        let pub_on = unsafe { sift_tbl_check_publication(rel) };
        let fr = (opts & TABLE_INSERT_FROZEN) != 0;
        let (cur_x, cur_sub, has_tr) = cur_xid_sub(rel)?;
        host_try(|eb| unsafe {
            sift_f2_pg_ser_op_try(
                rel,
                ptr::null_mut(),
                u64::from(INVALID_BLOCK_NUMBER) << 16,
                4,
                ptr::null_mut(),
                eb,
            )
        })?;
        if unsafe { sift_batch_route(n, pub_on, has_tr) } == SIFT_BATCH_DIRECT {
            host_try(|eb| unsafe {
                sift_rs_tbl_f2_bulk_insert(rel, s.cast(), sl, n, cid, fr, eb)
            })?;
            let x = unsafe { &*tbl_extra(s.cast()) };
            if x.has_exclusion {
                host_try(|eb| unsafe { sift_r3_stage_flush(rel, eb) })?;
            }
            if x.has_unique {
                if unsafe { sift_stage_rows(rel) } == 0 {
                    unsafe { sift_tbl_rowlock_staged_written(rel) };
                } else {
                    let nu = n.max(0) as usize;
                    let mut ts = Vec::with_capacity(nu);
                    for i in 0..nu {
                        ts.push(unsafe { sift_f2_pg_slot_tid(*sl.add(i)) });
                    }
                    let mut lo = vec![0u64; nu];
                    let mut hi = vec![0u64; nu];
                    let nr = unsafe {
                        sift_rs_f2_dml_coalesce_tids(
                            ts.as_ptr(),
                            n,
                            lo.as_mut_ptr(),
                            hi.as_mut_ptr(),
                        )
                    };
                    for i in 0..nr.max(0) as usize {
                        if !unsafe {
                            sift_tbl_rowlock_set_staged_range(rel, lo[i], hi[i], cur_x, cur_sub)
                        } {
                            host_try(|eb| unsafe { sift_r3_stage_flush(rel, eb) })?;
                            unsafe { sift_tbl_rowlock_staged_written(rel) };
                            break;
                        }
                    }
                }
            }
        } else {
            let by0 = stage_by(cur_x, 0)?;
            for i in 0..n.max(0) as usize {
                let mut k = [0u8; SIFT_BOUND_BYTES];
                let slot = unsafe { *sl.add(i) };
                let t = dml_stage_ver(
                    rel,
                    s.cast(),
                    slot,
                    if fr { FROZEN_XID } else { cur_x },
                    if fr { 0 } else { cid },
                    &mut k,
                )?;
                host_try(|eb| unsafe {
                    sift_rs_tbl_f2_publish_staged(
                        rel,
                        s.cast(),
                        t,
                        ptr::from_ref(&by0).cast(),
                        0,
                        eb,
                    )
                })?;
                if pub_on {
                    d_op(
                        6,
                        &mut CSiftF2PgIo {
                            p0: rel,
                            p1: slot,
                            a: SIFT_TBL_OP_INSERT,
                            ..Default::default()
                        },
                    )?;
                }
                host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
            }
        }
        d_op(
            4,
            &mut CSiftF2PgIo {
                p0: rel,
                a: 0,
                u0: n as u64,
                ..Default::default()
            },
        )?;
        Ok(())
    })
}
