//! Pure-Rust L0 core, xlog, hot-partition, and shard_dir PG leaf wrappers
//! replacing `src/host_pg/f2_l0_pg.c`, `f2_l0_pg_slab.c` hot helpers, and `f2_l0_pg_stage.c` shard_dir leaves.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering, fence};
use std::ffi::CString;

use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::CSiftPartTailView;
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_note_orphans;
use crate::f2_fsm_manifest_ffi::mf_io::CSiftManifestEdit;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::part_tail_commit_heads_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_write::commit_many_inner;
use crate::f2_storage::store::store_open_impl;
use crate::f2d_storage_ffi::abi::{CPartDesc, CRelFileLocator};
use crate::f2d_storage_ffi::compact_core_ffi::ext::sift_compact_release_outputs_quiet;
use crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::sift_maint_page_write_cost;
use crate::f2d_storage_ffi::l0_gc_retire_ffi::{
    CL0ShardDirData as GcL0ShardDirData, sift_l0_dir_release, sift_l0_dir_totals,
    sift_l0_flush_retire, sift_l0_gc_lock_shards, sift_l0_gc_submit, sift_l0_gc_unlock_shards,
};
use crate::f2d_storage_ffi::stor_pg::{
    SiftF2StorReq, st_fast, st_op, st_op_res, stor_globals, stor_rel_info, stor_store_info,
};
use crate::guard::host_try;
use crate::r3_f2_gp_ffi::bl_pg::{
    SiftF2BlReq, bl_dsm_fail, bl_fast, bl_op, bl_op_res, bl_phase_visit, sift_rs_l0_apply_page,
};
use crate::r3_f2_gp_ffi::build_ffi::CManifestEdit;
use crate::r3_f2_gp_ffi::du_pg::{mf_find_entry_inner, unit_to_status};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::l0_ffi::href::{
    sift_r3_l0_href_submit, sift_r3_l0h_request_flush_try, sift_r3_l0h_spare_abort,
    sift_r3_l0h_spare_fill_try, sift_r3_l0h_spare_release_try,
};
use crate::r3_f2_gp_ffi::l0_ffi::href_fetch::sift_r3_l0h_href_io_init;
use crate::r3_f2_gp_ffi::l0_ffi::pg_slab::CHrefIo;
use crate::r3_f2_gp_ffi::l0_ffi::pg_stage::sift_r3_sf_maint_here_available;
use crate::r3_f2_gp_ffi::l0_ffi::shard_dir::{
    CL0Flush, CL0PageIO, CL0ScanVisitor, CL0ShardShm, l0_scan_impl, sift_l0_flush_epoch,
    sift_l0_flush_pause, sift_l0_flush_resume, sift_l0_page_is_dir, sift_r3_l0_dir_create,
    sift_r3_l0_dir_promote, sift_r3_l0_dir_read, sift_r3_l0_flush_publish, sift_r3_l0_flush_seal,
    sift_r3_l0_shard_apply, sift_r3_l0_shm_load,
};
use crate::r3_f2_gp_ffi::l0_ffi::slab::{sift_r3_l0_slab_read_full, sift_r3_l0_slab_write_part};
use crate::r3_f2_gp_ffi::l0_ffi::slab_flush::{
    sift_l0_bounds_empty_known, sift_r3_l0_slab_flush_at, sift_r3_l0_slab_flush_cold,
};
use crate::r3_f2_gp_ffi::l0_ffi::{
    CL0Bounds, CL0Totals, CXlL0Append, SIFT_COMB_HOT_EPOCHS, SIFT_COMB_HOT_STREAK,
    SIFT_L0_COMPACT_HDR, SIFT_L0_DIR_HEAPREF, SIFT_L0_FLUSH_ASYNC, SIFT_L0_FLUSH_NONE,
    SIFT_L0_FLUSH_NOW, SIFT_L0_FLUSH_QUEUED, SIFT_L0_FLUSH_RUNNING, SIFT_L0_GC_APPLIED,
    SIFT_L0_GC_NO_PAGES, SIFT_L0_SHARD_ABS_MAX, SIFT_L0_SLAB_ADAPT_MAX_PAGES, SIFT_L0_SLAB_HEAPREF,
    SIFT_L0_SLAB_SEALED, SIFT_L0_SLAB_SHARD_DIR, SIFT_L0_SLAB_WATCHDOG_PAGES, SIFT_PT_L0_SLAB,
    SIFT_PT_PEND_DEL, sift_f2_spec_key_sig,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{
    CPartSpec, CRowBuf, sift_r3_rowbuf_new_named, sift_rowbuf_free,
};
use crate::r3_f2_gp_ffi::uniq_ffi::CL0HeapRef;
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf};

const SIFT_L0_TABLE_HOT_OFF: usize = 4_196_352;
const SIFT_L0_GC_SHARD_MASK: u32 = 255;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct DirFlushStamp {
    lsn: u64,
    used: u64,
    rows: u64,
    dels: u64,
    pages: u64,
}

#[repr(C)]
struct HotFlushCtx {
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    part: CPartDesc,
    has_part: bool,
    seal_committed: bool,
    committed: bool,
    seal_dir: u32,
    key_sig: u32,
    shards: *mut CL0Flush,
    epoch: u64,
    started: u64,
    stamp: DirFlushStamp,
}

#[repr(C)]
struct L0ShardCtx {
    io: *const CL0PageIO,
    shm: *mut CL0ShardShm,
    committed: *mut bool,
    leader_procno: i32,
    flush_now_pages: u32,
}

#[repr(C)]
struct L0GcReq {
    locator: CRelFileLocator,
    _pad0: u32,
    part_id: u64,
    shard_id: u16,
    _pad1: u16,
    expect_slab_blk: u32,
    expect_pd_blk: u32,
    _pad2: u32,
    rec: *const c_void,
    rec_bytes: u32,
    _pad3: [u32; 5],
}

pub use super::pg_l0_hot::*;
pub use super::pg_l0_hot_flush::*;
/* ---- `l0_ffi/mod.rs` hooks ---- */

pub unsafe fn sift_r3_l0_phase_visit(which: c_int) {
    unsafe { bl_phase_visit(1, which) };
}

pub unsafe fn sift_r3_l0_xlog_append_try(
    rel: *mut c_void,
    buf: c_int,
    rec: *const CXlL0Append,
    batch: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rv = unsafe { &*rec };
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 0;
    r.i32s[2] = buf;
    r.i32s[3] = i32::from(rv.is_new);
    r.u32s[0] = size_of::<CXlL0Append>() as u32;
    r.u32s[1] = u32::from(rv.batch_bytes);
    r.p[0] = rel;
    r.p[1] = rec.cast_mut().cast();
    r.p[2] = batch.cast_mut().cast();
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0_xlog_redo_try(xr: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut r1 = SiftF2BlReq::default();
        r1.i32s[0] = 0;
        r1.i32s[1] = 1;
        r1.p[0] = xr;
        unsafe { bl_op_res(4, &mut r1)? };
        let len = r1.u32s[0] as usize;
        let rec_sz = size_of::<CXlL0Append>();
        if len < rec_sz {
            return Err(corrupt_err(format!("sift L0 append record of {len} bytes")));
        }
        let rec = unsafe { &*r1.p[1].cast::<CXlL0Append>() };
        let bb = usize::from(rec.batch_bytes);
        let legacy = len != rec_sz;
        if rec.batch_bytes < SIFT_L0_COMPACT_HDR || (legacy && len != rec_sz + bb) {
            return Err(corrupt_err(format!(
                "sift L0 append record length {len} mismatches batch {bb}"
            )));
        }
        if !legacy && r1.i32s[2] == 0 {
            return Err(corrupt_err(
                "sift L0 append record missing block reference".to_owned(),
            ));
        }
        let mut r2 = SiftF2BlReq::default();
        r2.i32s[0] = 0;
        r2.i32s[1] = 2;
        r2.i32s[2] = i32::from(rec.is_new);
        r2.i32s[5] = i32::from(legacy);
        r2.p[0] = xr;
        unsafe { bl_op_res(4, &mut r2)? };
        let buf = r2.i32s[4];
        let step_res = (|| -> Result<(), SiftError> {
            if r2.i32s[3] != 0 {
                let batch = if legacy {
                    unsafe { r1.p[1].cast::<u8>().add(rec_sz).cast::<c_char>() }
                } else {
                    if r2.p[2].is_null() || r2.u64s[0] as usize != bb {
                        return Err(corrupt_err(format!(
                            "sift L0 append block data length {} mismatches batch {bb}",
                            r2.u64s[0]
                        )));
                    }
                    r2.p[2].cast::<c_char>()
                };
                unsafe { sift_rs_l0_apply_page(r2.p[1].cast(), r1.p[1], batch) };
                let mut r3 = SiftF2BlReq::default();
                r3.i32s[0] = 0;
                r3.i32s[1] = 3;
                r3.i32s[2] = buf;
                r3.u64s[0] = r1.u64s[0];
                unsafe { bl_op_res(4, &mut r3)? };
            }
            Ok(())
        })();
        if buf > 0 {
            let mut ur = crate::r3_f2_gp_ffi::du_pg::SiftF2DuReq::default();
            ur.i32s[0] = 2;
            ur.i32s[1] = buf;
            unsafe { crate::r3_f2_gp_ffi::du_pg::du_fast(1, &mut ur) };
        }
        step_res
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_l0_xlog_desc_try(
    buf: *mut c_void,
    xr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut r1 = SiftF2BlReq::default();
        r1.i32s[0] = 0;
        r1.i32s[1] = 1;
        r1.p[0] = xr;
        unsafe { bl_op_res(4, &mut r1)? };
        let len = r1.u32s[0] as usize;
        let msg = if len < size_of::<CXlL0Append>() {
            format!("short record of {len} bytes")
        } else {
            let rec = unsafe { &*r1.p[1].cast::<CXlL0Append>() };
            format!(
                "part {} new {} seal {} bytes {} chain_rows {}",
                rec.part_id, rec.is_new, rec.seal, rec.batch_bytes, rec.chain_rows
            )
        };
        if let Ok(cs) = CString::new(msg) {
            let mut r2 = SiftF2BlReq::default();
            r2.i32s[0] = 0;
            r2.i32s[1] = 4;
            r2.p[0] = buf;
            r2.p[1] = cs.as_ptr().cast_mut().cast();
            unsafe { bl_op_res(4, &mut r2)? };
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_l0_call_del_emit_try(
    emit: unsafe extern "C" fn(*mut c_void, *mut u64, c_int),
    arg: *mut c_void,
    ids: *mut u64,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 0;
    r.i32s[2] = n;
    r.p[0] = emit as *mut c_void;
    r.p[1] = arg;
    r.p[2] = ids.cast();
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0_stage_row_source_try(
    rel: *mut c_void,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 0;
    r.p[0] = rel;
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.i32s[2] };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0_manifest_route_try(
    rel: *mut c_void,
    routing: *mut c_void,
    key: *const u8,
    part_id_out: *mut u64,
    key_lo_out: *mut u8,
    key_hi_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 1;
    r.p[0] = rel;
    r.p[1] = routing;
    r.p[2] = key.cast_mut().cast();
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        let e = unsafe { &*r.p[2].cast::<sift_f2_manifest::SiftPartitionEntry>() };
        unsafe {
            *part_id_out = e.part_id;
            ptr::copy_nonoverlapping(e.key_lo.as_ptr(), key_lo_out, SIFT_BOUND_BYTES);
            ptr::copy_nonoverlapping(e.key_hi.as_ptr(), key_hi_out, SIFT_BOUND_BYTES);
        }
    }
    st
}

pub unsafe fn sift_r3_l0_rowbuf_new_try(
    spec: *const c_void,
    empty_spec: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let z = unsafe { core::mem::zeroed::<CPartSpec>() };
    let sp = if empty_spec {
        &raw const z
    } else {
        spec.cast::<CPartSpec>()
    };
    let mut rb: *mut CRowBuf = ptr::null_mut();
    let st = unsafe { sift_r3_rowbuf_new_named(sp, c"sift f2 rowbuf".as_ptr(), &mut rb, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = rb.cast() };
    }
    st
}

pub unsafe fn sift_r3_l0_bms_is_member(bms: *const c_void, x: c_int) -> bool {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 0;
    r.i32s[2] = x;
    r.p[0] = bms.cast_mut();
    unsafe { bl_fast(2, &mut r) };
    r.i32s[2] != 0
}

pub unsafe fn sift_r3_l0_bms_del_member(bms: *mut c_void, x: c_int) -> *mut c_void {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 1;
    r.i32s[2] = x;
    r.p[0] = bms;
    unsafe { bl_fast(2, &mut r) };
    r.p[1]
}

pub unsafe fn sift_r3_l0_bms_add_member_try(
    bms: *mut c_void,
    x: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 4;
    r.i32s[2] = x;
    r.p[0] = bms;
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[1] };
    }
    st
}

pub unsafe fn sift_r3_l0_bms_free(bms: *mut c_void) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 2;
    r.p[0] = bms;
    unsafe { bl_fast(2, &mut r) };
}

pub unsafe fn sift_r3_l0_spool_pool_try(
    pool: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 5;
    r.p[0] = pool;
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[1] };
    }
    st
}

pub unsafe fn sift_r3_l0_spool_write_top_try(
    sp: *mut c_void,
    data: *const c_void,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 6;
    r.p[0] = sp;
    r.p[1] = data.cast_mut();
    r.u64s[0] = len as u64;
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0_spool_rewind_try(sp: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 14;
    r.i32s[1] = 3;
    r.p[0] = sp;
    unsafe { st_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0_spool_read_try(
    sp: *mut c_void,
    dst: *mut c_void,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 14;
    r.i32s[1] = 2;
    r.p[0] = sp;
    r.p[1] = dst;
    r.u64s[0] = len as u64;
    unsafe { st_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0_spool_close(sp: *mut c_void) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 8;
    r.i32s[1] = 7;
    r.p[0] = sp;
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_r3_l0_cdi_restore_updates_try(
    rel: *mut c_void,
    st: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 3;
    r.p[0] = rel;
    r.p[1] = st;
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0_part_tail_read_try(
    rel: *mut c_void,
    entry: *const c_void,
    l0_head_out: *mut u32,
    bounds_out: *mut CL0Bounds,
    tv_buf: *mut c_void,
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
    rel: *mut c_void,
    part_id: u64,
    kind: c_int,
    nowait: bool,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let k = if kind == 0 { 20986 } else { 20987 }; // SIFT_PART_CHANGE=0x51FA, SIFT_PART_FLUSH=0x51FB
    unsafe {
        crate::r3_core_ffi::part_lock::sift_rs_r3_part_lock_acquire(
            rel,
            part_id as u32,
            k,
            7,
            nowait,
            got_out,
            err,
        )
    }
}

pub unsafe fn sift_r3_l0_slab_flush_at_prep_try(
    rel: *mut c_void,
    part_id: u64,
    skip_out: *mut bool,
    started_out: *mut u64,
    active_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 0;
    r.p[0] = rel;
    r.u64s[0] = part_id;
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        let skip = r.i32s[2] != 0 || unsafe { bl_dsm_fail(c"l0_slab_flush_skip") };
        unsafe {
            *started_out = r.u64s[1];
            *active_out = r.i32s[3] != 0;
            *skip_out = skip;
        }
    }
    st
}

pub unsafe fn sift_r3_l0_manifest_lock_part_try(
    rel: *mut c_void,
    part_id: *mut u64,
    key_lo: *mut *const u8,
    entry_buf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 7;
    r.p[0] = rel;
    r.u64s[0] = unsafe { *part_id };
    r.p[1] = unsafe { (*key_lo).cast_mut().cast() };
    r.p[2] = entry_buf;
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *part_id = r.u64s[0];
            *key_lo = r.p[1].cast();
        }
    }
    st
}

pub unsafe fn sift_r3_l0_note_slab_flush(href: bool) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 3;
    r.i32s[2] = i32::from(href);
    unsafe { bl_fast(2, &mut r) };
}

pub unsafe fn sift_r3_l0_pace_pay_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 1;
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0_post_flush_try(
    rel: *mut c_void,
    entry_buf: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 2;
    r.p[0] = rel;
    r.p[1] = entry_buf.cast_mut();
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0_manifest_route_check_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    entry_buf: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::r3_f2_gp_ffi::bl_pg::bl_req(1, 2, rel, key_lo.cast_mut().cast());
    r.u64s[0] = part_id;
    r.p[2] = key_hi.cast_mut().cast();
    r.p[3] = entry_buf;
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = r.i32s[2] != 0 };
    }
    st
}

pub unsafe fn sift_r3_l0_part_tail_widen_bounds_try(
    rel: *mut c_void,
    entry_buf: *const c_void,
    tv_buf: *const c_void,
    bounds: *const CL0Bounds,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 8;
    r.p[0] = rel;
    r.p[1] = entry_buf.cast_mut();
    r.p[2] = tv_buf.cast_mut();
    r.p[3] = bounds.cast_mut().cast();
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0_hot_table_try_c() -> *mut c_void {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 0;
    unsafe { bl_fast(2, &mut r) };
    r.p[0]
}

pub unsafe fn sift_r3_l0_hot_table_gc(t: *mut c_void) -> *mut c_void {
    t
}

pub unsafe fn sift_r3_l0_hot_table_hot(t: *mut c_void) -> *mut c_void {
    unsafe { t.cast::<u8>().add(SIFT_L0_TABLE_HOT_OFF).cast() }
}

pub unsafe fn sift_r3_l0_hot_scan_dir_try(
    rel: *mut c_void,
    part_id: u64,
    anchor: u32,
    page_cb: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_char)>,
    slab_cb: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut h = CHrefIo::zeroed();
        unsafe { sift_r3_l0h_href_io_init((&raw mut h).cast(), rel, part_id as u32) };
        let v = CL0ScanVisitor {
            page: page_cb,
            slab: slab_cb,
            ctx,
            ..Default::default()
        };
        let ho = unsafe { stor_globals().u32s[2] };
        let r = l0_scan_impl(&h.io, anchor, &v, true);
        if r.is_err() {
            let mut cr = SiftF2BlReq::default();
            cr.i32s[0] = 2;
            cr.i32s[1] = 7;
            cr.p[0] = (&raw mut h.x).cast();
            cr.u32s[0] = ho;
            cr.i32s[2] = h.rd;
            unsafe { bl_fast(2, &mut cr) };
        }
        r
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_l0_hot_my_shard() -> u32 {
    if unsafe { bl_dsm_fail(c"l0_shard_0") } {
        return 0;
    }
    if unsafe { bl_dsm_fail(c"l0_shard_1") } {
        return 1;
    }
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 1;
    unsafe { bl_fast(2, &mut r) };
    r.u32s[0]
}

pub unsafe fn sift_r3_l0_hot_partition_is_hot(rel: *mut c_void, part_id: u64, busy: bool) -> bool {
    let mut qr = SiftF2BlReq::default();
    qr.i32s[0] = 1;
    qr.i32s[1] = 2;
    qr.p[0] = rel;
    qr.u64s[0] = part_id;
    qr.u32s[0] = 0;
    unsafe { bl_fast(2, &mut qr) };
    let q = qr.p[1].cast::<u8>();
    let streak = unsafe { &*q.add(20).cast::<AtomicU32>() };
    let hot_ep = unsafe { &*q.add(24).cast::<AtomicU32>() };
    if !busy {
        if streak.load(Ordering::Relaxed) != 0 {
            streak.store(0, Ordering::Relaxed);
        }
    } else if streak.fetch_add(1, Ordering::Relaxed).wrapping_add(1) >= SIFT_COMB_HOT_STREAK {
        hot_ep.store(SIFT_COMB_HOT_EPOCHS, Ordering::Relaxed);
    }
    let mut hr = SiftF2BlReq::default();
    hr.i32s[0] = 2;
    hr.i32s[1] = 11;
    hr.p[0] = q.cast();
    unsafe { bl_fast(2, &mut hr) };
    hr.i32s[2] != 0
}

/* ---- `l0_ffi/shard_dir/{mod,apply}.rs` hooks ---- */

pub unsafe fn sift_r3_l0s_io_alloc_pooled_try(
    io: *const CL0PageIO,
    out_blks: *mut u32,
    n: c_int,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::bl_pg::bl_op_bool(
            4,
            4,
            7,
            n,
            io.cast_mut().cast(),
            out_blks.cast(),
            3,
            ok_out,
            err,
        )
    }
}

pub unsafe fn sift_r3_l0s_io_rec_abort_try(
    io: *const CL0PageIO,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 11;
    r.p[0] = io.cast_mut().cast();
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0s_test_rotate_fail_try(err: *mut SiftErrBuf) -> SiftStatus {
    if unsafe { bl_dsm_fail(c"l0_shard_rotate") } {
        return unsafe {
            unit_to_status(
                Err(SiftError::Limit {
                    msg: "sift test: hot shard rotate_slab failed (l0_shard_rotate)".to_owned(),
                    detail: String::new(),
                    hint: String::new(),
                }),
                err,
            )
        };
    }
    SiftStatus::Ok
}

pub unsafe fn sift_r3_l0s_call_anchor_try(
    cb: unsafe extern "C" fn(*mut c_void, u32, CL0Totals),
    ctx: *mut c_void,
    anchor: u32,
    totals: CL0Totals,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 5;
    r.p[0] = cb as *mut c_void;
    r.p[1] = ctx;
    r.u32s[0] = anchor;
    r.u32s[1] = totals.pages;
    r.u64s[0] = totals.rows;
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0s_visit_page_try(
    v: *const CL0ScanVisitor,
    blk: u32,
    pg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 13;
    r.p[0] = v.cast_mut().cast();
    r.p[1] = pg.cast_mut().cast();
    r.u32s[0] = blk;
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0s_visit_after_try(
    v: *const CL0ScanVisitor,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 14;
    r.p[0] = v.cast_mut().cast();
    r.u32s[0] = blk;
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0s_visit_slab_try(
    v: *const CL0ScanVisitor,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 15;
    r.p[0] = v.cast_mut().cast();
    r.u32s[0] = blk;
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0s_visit_refs_try(
    v: *const CL0ScanVisitor,
    refs: *const CL0HeapRef,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 16;
    r.p[0] = v.cast_mut().cast();
    r.p[1] = refs.cast_mut().cast();
    r.u32s[0] = n;
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0s_visit_batch_try(
    v: *const CL0ScanVisitor,
    rec: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 17;
    r.p[0] = v.cast_mut().cast();
    r.p[1] = rec.cast_mut();
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0s_visit_dels_try(
    v: *const CL0ScanVisitor,
    recs: *const c_void,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 18;
    r.p[0] = v.cast_mut().cast();
    r.p[1] = recs.cast_mut();
    r.u32s[0] = u32::from(n);
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0s_visit_stop_try(
    v: *const CL0ScanVisitor,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 19;
    r.p[0] = v.cast_mut().cast();
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.i32s[2] != 0 };
    }
    st
}
