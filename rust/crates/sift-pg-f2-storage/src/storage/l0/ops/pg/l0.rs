use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::manifest::mf::rt_tail::part_tail_read_inner;
use crate::f2::storage::abi::base::{CPartDesc, CRelFileLocator};
use crate::f2::storage::abi::consts::SIFT_L0_TABLE_HOT_OFF;
use crate::f2::storage::build::bl::{
    BuildRuntime, StageRows, bl_dsm_fail, bl_phase_visit, sift_rs_l0_apply_page,
};
use crate::f2::storage::build::du::unit_to_status;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::ops::href_fetch::sift_r3_l0h_href_io_init;
use crate::f2::storage::l0::ops::pg::slab::CHrefIo;
use crate::f2::storage::l0::ops::shard_dir::{
    CL0Flush, CL0PageIO, CL0ScanVisitor, CL0ShardShm, l0_scan_impl,
};
use crate::f2::storage::l0::ops::{
    CL0Bounds, CL0Totals, CXlL0Append, SIFT_COMB_HOT_EPOCHS, SIFT_COMB_HOT_STREAK,
    SIFT_L0_COMPACT_HDR,
};
use crate::f2::storage::l0::rowbuf::{CPartSpec, sift_r3_rowbuf_new_named};
use crate::f2::storage::l0::uniq::CL0HeapRef;
use crate::f2::storage::root::stor::{PartitionTier, StoreLayout, stor_globals};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::handles::SiftPartitionEntry;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use std::ffi::CString;
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct DirFlushStamp {
    pub lsn: u64,
    pub used: u64,
    pub rows: u64,
    pub dels: u64,
    pub pages: u64,
}
#[repr(C)]
#[derive(Debug)]
pub struct HotFlushCtx {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub part: CPartDesc,
    pub has_part: bool,
    pub seal_committed: bool,
    pub committed: bool,
    pub seal_dir: u32,
    pub key_sig: u32,
    pub shards: *mut CL0Flush,
    pub epoch: u64,
    pub started: u64,
    pub stamp: DirFlushStamp,
}
#[repr(C)]
#[derive(Debug)]
pub struct L0ShardCtx {
    pub io: *const CL0PageIO,
    pub shm: *mut CL0ShardShm,
    pub committed: *mut bool,
    pub leader_procno: i32,
    pub flush_now_pages: u32,
}
#[repr(C)]
#[derive(Debug)]
pub struct L0GcReq {
    pub locator: CRelFileLocator,
    pub _pad0: u32,
    pub part_id: u64,
    pub shard_id: u16,
    pub _pad1: u16,
    pub expect_slab_blk: u32,
    pub expect_pd_blk: u32,
    pub _pad2: u32,
    pub rec: *const c_void,
    pub rec_bytes: u32,
    pub _pad3: [u32; 5],
}
pub use crate::storage::l0::ops::pg::l0_hot::*;
pub use crate::storage::l0::ops::pg::l0_hot_flush::*;
/* ---- `l0_ffi/mod.rs` hooks ---- */
pub unsafe fn sift_r3_l0_phase_visit(which: c_int) {
    unsafe { bl_phase_visit(1, which) };
}
pub unsafe fn sift_r3_l0_xlog_append_try(
    rel: *mut HostRel,
    buf: c_int,
    rec: *const CXlL0Append,
    batch: *const c_char,
) -> Result<(), SiftError> {
    let rv = unsafe { &*rec };
    let mut r = StageRows {
        result_code: buf,
        count: i32::from(rv.is_new),
        oid: size_of::<CXlL0Append>() as u32,
        block: u32::from(rv.batch_bytes),
        rows: rec.cast_mut().cast(),
        page: batch.cast_mut().cast(),
        ..StageRows::new(0, 0, rel.cast())
    };
    unsafe { r.append_result() }
}
pub unsafe fn sift_r3_l0_xlog_redo_try(xr: *mut c_void) -> Result<(), SiftError> {
    (|| -> Result<(), SiftError> {
        let mut r1 = StageRows::new(0, 1, xr.cast());
        unsafe { r1.append_result()? };
        let len = r1.oid as usize;
        let rec_sz = size_of::<CXlL0Append>();
        if len < rec_sz {
            return Err(corrupt_err(format!("sift L0 append record of {len} bytes")));
        }
        let rec = unsafe { &*r1.rows.cast::<CXlL0Append>() };
        let bb = usize::from(rec.batch_bytes);
        let legacy = len != rec_sz;
        if rec.batch_bytes < SIFT_L0_COMPACT_HDR as u16 || (legacy && len != rec_sz + bb) {
            return Err(corrupt_err(format!(
                "sift L0 append record length {len} mismatches batch {bb}"
            )));
        }
        if !legacy && r1.result_code == 0 {
            return Err(corrupt_err(
                "sift L0 append record missing block reference".to_owned(),
            ));
        }
        let mut r2 = StageRows {
            mode: 2,
            result_code: i32::from(rec.is_new),
            ..Default::default()
        };
        r2.ordinal = i32::from(legacy);
        r2.relation = xr.cast();
        unsafe { r2.append_result()? };
        let buf = r2.detail;
        let step_res = (|| -> Result<(), SiftError> {
            if r2.count != 0 {
                let batch = if legacy {
                    unsafe { r1.rows.byte_add(rec_sz).cast::<c_char>() }
                } else {
                    if r2.page.is_null() || r2.value as usize != bb {
                        return Err(corrupt_err(format!(
                            "sift L0 append block data length {} mismatches batch {bb}",
                            r2.value
                        )));
                    }
                    r2.page.cast::<c_char>()
                };
                unsafe { sift_rs_l0_apply_page(r2.rows.cast(), r1.rows, batch) };
                let mut r3 = StageRows {
                    mode: 3,
                    result_code: buf,
                    value: r1.value,
                    ..Default::default()
                };
                unsafe { r3.append_result()? };
            }
            Ok(())
        })();
        if buf > 0 {
            {
                crate::f2::storage::build::du::unlock_release_buf(buf)
            };
        }
        step_res
    })()
}
pub unsafe fn sift_r3_l0_xlog_desc_try(buf: *mut u8, xr: *mut c_void) -> Result<(), SiftError> {
    (|| -> Result<(), SiftError> {
        let mut r1 = StageRows::new(0, 1, xr.cast());
        unsafe { r1.append_result()? };
        let len = r1.oid as usize;
        let msg = if len < size_of::<CXlL0Append>() {
            format!("short record of {len} bytes")
        } else {
            let rec = unsafe { &*r1.rows.cast::<CXlL0Append>() };
            format!(
                "part {} new {} seal {} bytes {} chain_rows {}",
                rec.part_id, rec.is_new, rec.seal, rec.batch_bytes, rec.chain_rows
            )
        };
        if let Ok(cs) = CString::new(msg) {
            let mut r2 = StageRows {
                rows: (cs.as_ptr().cast_mut()).cast(),
                ..StageRows::new(0, 4, buf.cast())
            };
            unsafe { r2.append_result()? };
        }
        Ok(())
    })()
}
pub unsafe fn sift_r3_l0_stage_row_source_try(
    rel: *mut HostRel,
    out: *mut c_int,
) -> Result<(), SiftError> {
    let mut r = StageRows::new(1, 0, rel.cast());
    unsafe { r.append_result() }?;
    unsafe { *out = r.result_code };
    Ok(())
}
pub unsafe fn sift_r3_l0_manifest_route_try(
    rel: *mut HostRel,
    routing: *mut c_void,
    key: *const u8,
    part_id_out: &mut u64,
    key_lo_out: *mut u8,
    key_hi_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows {
        rows: routing.cast(),
        page: key.cast_mut().cast(),
        ..StageRows::new(1, 1, rel.cast())
    };
    let st = unsafe { r.append(err) };
    if st == SiftStatus::Ok {
        let e = unsafe { &*r.page.cast::<sift_f2_manifest::SiftPartitionEntry>() };
        unsafe {
            *part_id_out = e.part_id;
            ptr::copy_nonoverlapping(e.key_lo.as_ptr(), key_lo_out, SIFT_BOUND_BYTES);
            ptr::copy_nonoverlapping(e.key_hi.as_ptr(), key_hi_out, SIFT_BOUND_BYTES);
        }
    }
    st
}
pub unsafe fn sift_r3_l0_rowbuf_new_try(
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    empty_spec: bool,
    out: &mut *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let z = core::mem::zeroed::<CPartSpec>();
        let sp = if empty_spec {
            &raw const z
        } else {
            spec.cast::<CPartSpec>()
        };
        let mut rb = ptr::null_mut();
        let st = sift_r3_rowbuf_new_named(sp, c"sift f2 rowbuf".as_ptr(), &mut rb, err);
        if st == SiftStatus::Ok {
            *out = rb.cast();
        }
        st
    }
}
pub unsafe fn sift_r3_l0_bms_is_member(bms: *const sift_abi::PgBitmapset, x: c_int) -> bool {
    let mut r = BuildRuntime {
        result_code: x,
        state: bms.cast_mut().cast(),
        ..Default::default()
    };
    unsafe { r.inspect() };
    r.result_code != 0
}
pub unsafe fn sift_r3_l0_bms_del_member(bms: *mut sift_abi::PgBitmapset, x: c_int) -> *mut c_void {
    let mut r = BuildRuntime {
        mode: 1,
        result_code: x,
        state: bms.cast(),
        ..Default::default()
    };
    unsafe { r.inspect() };
    r.relation.cast()
}
pub unsafe fn sift_r3_l0_bms_add_member_try(
    bms: *mut sift_abi::PgBitmapset,
    x: c_int,
    out: &mut *mut sift_abi::PgBitmapset,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows {
        result_code: x,
        ..StageRows::new(1, 4, bms.cast())
    };
    let st = unsafe { r.append(err) };
    if st == SiftStatus::Ok {
        *out = r.rows.cast();
    }
    st
}
pub unsafe fn sift_r3_l0_bms_free(bms: *mut sift_abi::PgBitmapset) {
    let mut r = BuildRuntime {
        mode: 2,
        state: bms.cast(),
        ..Default::default()
    };
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_l0_spool_pool_try(
    pool: *mut c_void,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows::new(1, 5, pool.cast());
    let st = unsafe { r.append(err) };
    if st == SiftStatus::Ok {
        *out = r.rows;
    }
    st
}
pub unsafe fn sift_r3_l0_spool_write_top_try(
    sp: *mut sift_abi::handles::SiftAggSpec,
    data: *const u8,
    len: usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows {
        rows: data.cast_mut().cast(),
        value: len as u64,
        ..StageRows::new(1, 6, sp.cast())
    };
    unsafe { r.append(err) }
}
pub unsafe fn sift_r3_l0_spool_rewind_try(
    sp: *mut sift_abi::handles::SiftAggSpec,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = PartitionTier::new(14, 3, sp.cast());
    unsafe { r.read(err) }
}
pub unsafe fn sift_r3_l0_spool_read_try(
    sp: *mut sift_abi::handles::SiftAggSpec,
    dst: *mut u8,
    len: usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = PartitionTier {
        partition: dst.cast(),
        value: len as u64,
        ..PartitionTier::new(14, 2, sp.cast())
    };
    unsafe { r.read(err) }
}
pub unsafe fn sift_r3_l0_spool_close(sp: *mut sift_abi::handles::SiftAggSpec) {
    let mut r = StoreLayout {
        kind: 8,
        mode: 7,
        store: sp.cast(),
        ..Default::default()
    };
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_l0_cdi_restore_updates_try(
    rel: *mut HostRel,
    st: *mut sift_abi::HostTransactionStage,
) -> Result<(), SiftError> {
    let mut r = StageRows {
        rows: st.cast(),
        ..StageRows::new(1, 3, rel.cast())
    };
    unsafe { r.append_result() }
}
pub unsafe fn sift_r3_l0_part_tail_read_try(
    rel: *mut HostRel,
    entry: *const SiftPartitionEntry,
    l0_head_out: *mut u32,
    bounds_out: *mut CL0Bounds,
    tv_buf: *mut CSiftPartTailView,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = part_tail_read_inner(
        rel,
        unsafe { &*entry.cast::<sift_f2_manifest::SiftPartitionEntry>() },
        unsafe { &mut *tv_buf.cast::<CSiftPartTailView>() },
    );
    if res.is_ok() {
        let tv = unsafe { &*tv_buf.cast::<CSiftPartTailView>() };
        unsafe {
            *l0_head_out = tv.l0_head;
            ptr::copy_nonoverlapping(
                (&raw const tv.l0_bounds).cast::<u8>(),
                bounds_out.cast::<u8>(),
                size_of::<CL0Bounds>(),
            );
        }
    }
    unsafe { unit_to_status(res, err) }
}
pub unsafe fn sift_r3_l0_part_lock_acquire_try(
    rel: *mut HostRel,
    part_id: u64,
    kind: c_int,
    nowait: bool,
    got_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let k = if kind == 0 { 20986 } else { 20987 }; // SIFT_PART_CHANGE=0x51FA, SIFT_PART_FLUSH=0x51FB
    unsafe {
        crate::host::sift_rs_r3_part_lock_acquire(rel, part_id as u32, k, 7, nowait, got_out, err)
    }
}
pub unsafe fn sift_r3_l0_slab_flush_at_prep_try(
    rel: *mut HostRel,
    part_id: u64,
    skip_out: &mut bool,
    started_out: &mut u64,
    active_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows {
        value: part_id,
        ..StageRows::new(2, 0, rel.cast())
    };
    let st = unsafe { r.append(err) };
    if st == SiftStatus::Ok {
        let skip = r.result_code != 0 || unsafe { bl_dsm_fail(c"l0_slab_flush_skip") };
        *started_out = r.size;
        *active_out = r.count != 0;
        *skip_out = skip;
    }
    st
}
pub unsafe fn sift_r3_l0_manifest_lock_part_try(
    rel: *mut HostRel,
    part_id: *mut u64,
    key_lo: &mut *const u8,
    entry_buf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows::default();
    r.kind = 1;
    r.mode = 7;
    r.relation = rel.cast();
    r.value = unsafe { *part_id };
    r.rows = (*key_lo).cast_mut().cast();
    r.page = entry_buf;
    let st = unsafe { r.append(err) };
    if st == SiftStatus::Ok {
        unsafe {
            *part_id = r.value;
            *key_lo = r.rows.cast();
        }
    }
    st
}
pub unsafe fn sift_r3_l0_note_slab_flush(href: bool) {
    let mut r = BuildRuntime {
        kind: 1,
        mode: 3,
        result_code: i32::from(href),
        ..Default::default()
    };
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_l0_pace_pay_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = StageRows {
        kind: 2,
        mode: 1,
        ..Default::default()
    };
    unsafe { r.append(err) }
}
pub unsafe fn sift_r3_l0_post_flush_try(
    rel: *mut HostRel,
    entry_buf: *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows {
        rows: entry_buf.cast_mut().cast(),
        ..StageRows::new(2, 2, rel.cast())
    };
    unsafe { r.append(err) }
}
pub unsafe fn sift_r3_l0_manifest_route_check_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    entry_buf: *mut c_void,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows {
        rows: key_lo.cast_mut().cast(),
        ..StageRows::new(1, 2, rel.cast())
    };
    r.value = part_id;
    r.page = key_hi.cast_mut().cast();
    r.buffer = entry_buf;
    let st = unsafe { r.append(err) };
    if st == SiftStatus::Ok {
        *ok_out = r.result_code != 0;
    }
    st
}
pub unsafe fn sift_r3_l0_part_tail_widen_bounds_try(
    rel: *mut HostRel,
    entry_buf: *const c_void,
    tv_buf: *const c_void,
    bounds: *const CL0Bounds,
) -> Result<(), SiftError> {
    let mut r = StageRows {
        rows: entry_buf.cast_mut().cast(),
        page: tv_buf.cast_mut().cast(),
        buffer: bounds.cast_mut().cast(),
        ..StageRows::new(1, 8, rel.cast())
    };
    unsafe { r.append_result() }
}
pub unsafe fn sift_r3_l0_hot_table_try_c() -> *mut c_void {
    let mut r = BuildRuntime {
        kind: 1,
        ..Default::default()
    };
    unsafe { r.inspect() };
    r.state
}
pub unsafe fn sift_r3_l0_hot_table_gc(t: *mut c_void) -> *mut c_void {
    t
}
pub unsafe fn sift_r3_l0_hot_table_hot(t: *mut c_void) -> *mut c_void {
    unsafe { t.byte_add(SIFT_L0_TABLE_HOT_OFF) }
}
pub unsafe fn sift_r3_l0_hot_scan_dir_try(
    rel: *mut HostRel,
    part_id: u64,
    anchor: u32,
    page_cb: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_char)>,
    slab_cb: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    ctx: *mut c_void,
) -> Result<(), SiftError> {
    (|| -> Result<(), SiftError> {
        let mut h = CHrefIo::zeroed();
        unsafe { sift_r3_l0h_href_io_init((&raw mut h).cast(), rel, part_id as u32) };
        let v = CL0ScanVisitor {
            page: page_cb,
            slab: slab_cb,
            ctx,
            ..Default::default()
        };
        let ho = stor_globals().part_id;
        let r = l0_scan_impl(&h.io, anchor, &v, true);
        if r.is_err() {
            let mut cr = BuildRuntime::default();
            cr.kind = 2;
            cr.mode = 7;
            cr.state = (&raw mut h.x).cast();
            cr.oid = ho;
            cr.result_code = h.rd;
            unsafe { cr.inspect() };
        }
        r
    })()
}
pub unsafe fn sift_r3_l0_hot_my_shard() -> u32 {
    if unsafe { bl_dsm_fail(c"l0_shard_0") } {
        return 0;
    }
    if unsafe { bl_dsm_fail(c"l0_shard_1") } {
        return 1;
    }
    let mut r = BuildRuntime {
        kind: 1,
        mode: 1,
        ..Default::default()
    };
    unsafe { r.inspect() };
    r.oid
}
pub unsafe fn sift_r3_l0_hot_partition_is_hot(rel: *mut HostRel, part_id: u64, busy: bool) -> bool {
    let mut qr = BuildRuntime {
        kind: 1,
        mode: 2,
        state: rel.cast(),
        value: part_id,
        ..Default::default()
    };
    unsafe { qr.inspect() };
    let q = qr.relation.cast::<u8>();
    let streak = unsafe { &*q.add(20).cast::<AtomicU32>() };
    let hot_ep = unsafe { &*q.add(24).cast::<AtomicU32>() };
    if !busy {
        if streak.load(Ordering::Relaxed) != 0 {
            streak.store(0, Ordering::Relaxed);
        }
    } else if streak.fetch_add(1, Ordering::Relaxed).wrapping_add(1) >= SIFT_COMB_HOT_STREAK {
        hot_ep.store(SIFT_COMB_HOT_EPOCHS, Ordering::Relaxed);
    }
    let mut hr = BuildRuntime {
        kind: 2,
        mode: 11,
        state: q.cast(),
        ..Default::default()
    };
    unsafe { hr.inspect() };
    hr.result_code != 0
}
/* ---- `l0_ffi/shard_dir/{mod,apply}.rs` hooks ---- */
pub unsafe fn sift_r3_l0s_io_alloc_pooled_try(
    io: *const CL0PageIO,
    out_blks: *mut u32,
    n: c_int,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        {
            let mut request = StageRows {
                result_code: n,
                rows: out_blks.cast(),
                ..StageRows::new(4, 7, io.cast_mut().cast())
            };
            let status = request.append(err);
            if status.is_ok() {
                *ok_out = request.count != 0;
            }
            status
        }
    })
}
pub unsafe fn sift_r3_l0s_io_rec_abort_try(
    io: *const CL0PageIO,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows::new(4, 11, io.cast_mut().cast());
    unsafe { r.append(err) }
}
pub unsafe fn sift_r3_l0s_test_rotate_fail_try() -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        if bl_dsm_fail(c"l0_shard_rotate") {
            return unit_to_status(
                Err(SiftError::limit(
                    "sift test: hot shard rotate_slab failed (l0_shard_rotate)",
                    "Reset sift.test_dsm_fail.",
                )),
                err,
            );
        }
        SiftStatus::Ok
    })
}
pub unsafe fn sift_r3_l0s_call_anchor_try(
    cb: unsafe extern "C" fn(*mut c_void, u32, CL0Totals),
    ctx: *mut c_void,
    anchor: u32,
    totals: CL0Totals,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|__eb| {
        let err: *mut sift_abi::SiftErrBuf = __eb;
        let mut r = StageRows {
            rows: ctx.cast(),
            oid: anchor,
            block: totals.pages,
            value: totals.rows,
            ..StageRows::new(4, 5, (cb as *mut u8).cast())
        };
        unsafe { r.append(err) }
    })
}
pub unsafe fn sift_r3_l0s_visit_page_try(
    v: *const CL0ScanVisitor,
    blk: u32,
    pg: *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows {
        rows: pg.cast_mut().cast(),
        oid: blk,
        ..StageRows::new(4, 13, v.cast_mut().cast())
    };
    unsafe { r.append(err) }
}
pub unsafe fn sift_r3_l0s_visit_after_try(
    v: *const CL0ScanVisitor,
    blk: u32,
) -> Result<(), SiftError> {
    let mut r = StageRows {
        oid: blk,
        ..StageRows::new(4, 14, v.cast_mut().cast())
    };
    unsafe { r.append_result() }
}
pub unsafe fn sift_r3_l0s_visit_slab_try(
    v: *const CL0ScanVisitor,
    blk: u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut r = StageRows {
            oid: blk,
            ..StageRows::new(4, 15, v.cast_mut().cast())
        };
        unsafe { r.append(err) }
    })
}
pub unsafe fn sift_r3_l0s_visit_refs_try(
    v: *const CL0ScanVisitor,
    refs: *const CL0HeapRef,
    n: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows {
        rows: refs.cast_mut().cast(),
        oid: n,
        ..StageRows::new(4, 16, v.cast_mut().cast())
    };
    unsafe { r.append(err) }
}
pub unsafe fn sift_r3_l0s_visit_batch_try(
    v: *const CL0ScanVisitor,
    rec: *const c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut r = StageRows {
            rows: rec.cast_mut().cast(),
            ..StageRows::new(4, 17, v.cast_mut().cast())
        };
        unsafe { r.append(err) }
    })
}
pub unsafe fn sift_r3_l0s_visit_dels_try(
    v: *const CL0ScanVisitor,
    recs: *const c_void,
    n: u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows {
        rows: recs.cast_mut().cast(),
        oid: u32::from(n),
        ..StageRows::new(4, 18, v.cast_mut().cast())
    };
    unsafe { r.append(err) }
}
pub unsafe fn sift_r3_l0s_visit_stop_try(
    v: *const CL0ScanVisitor,
    out: &mut bool,
) -> Result<(), SiftError> {
    let mut r = StageRows::new(4, 19, v.cast_mut().cast());
    unsafe { r.append_result() }?;
    *out = r.result_code != 0;
    Ok(())
}
