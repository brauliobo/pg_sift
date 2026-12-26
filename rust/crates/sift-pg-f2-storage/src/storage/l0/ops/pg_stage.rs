//! Pure-Rust txn stage and stage-flush PG leaf wrappers replacing
//! `src/host_pg/f2_l0_pg_stage.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2::manifest::fsm_rt_release::release_inner;
use crate::f2::manifest::fsm_rt_sweep::sift_fsm_note_orphans;
use crate::f2::manifest::mf_io::CSiftManifestEdit;
use crate::f2::manifest::mf_rt_write::commit_many_inner;
use crate::f2::storage::abi::base::{CExtent, CPartDesc, CRelFileLocator};
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::build::bl_pg::{
    SiftF2BlReq, bl_dsm_fail, bl_fast, bl_op, bl_op_res, bl_phase_visit,
};
use crate::f2::storage::build::du_pg::unit_to_status;
use crate::f2::storage::common::scope_alloc;
use crate::f2::storage::l0::ops::href_fetch::sift_r3_l0h_href_stage_values_try;
use crate::f2::storage::l0::ops::pg_l0::sift_r3_l0_stage_row_source_try;
use crate::f2::storage::l0::ops::stage_exports::{sift_stage_bulk_budget, sift_stage_set_bulk};
use crate::f2::storage::l0::rowbuf::{CPartSpec, CRowBuf};
use crate::f2::storage::root::entry::sift_batch_flush_rows;
use crate::f2::storage::root::stor_pg::{
    SiftF2StorReq, st_op_res, stor_globals, stor_mcxt_alloc_zero, stor_mcxt_create, stor_rel_info,
    stor_store_info,
};
use crate::guard::host_try;

use crate::abi::consts::SIFT_F2_HOST_INDEX;
use crate::f2::consts::RELKIND_INDEX;

// Verified `SiftTxnStage` offsets (sizeof = 608)
const STG_CX: usize = 0;
const STG_RELID: usize = 8;
const STG_LOCATOR: usize = 12;
const STG_SPEC: usize = 24;
const STG_MEM_BYTES: usize = 440;
const STG_TOTAL_ROWS: usize = 448;
const STG_TID_MIN: usize = 464;
const STG_BULK_ROWS: usize = 568;
const STG_ROW_SOURCE: usize = 600;

/* ---- `l0_ffi/stage.rs` hooks ---- */

pub unsafe fn sift_r3_stg_define_gucs() {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 16;
    unsafe { bl_fast(2, &mut r) };
}

pub unsafe fn sift_r3_stg_work_mem_bytes() -> u64 {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 9;
    unsafe { bl_fast(2, &mut r) };
    r.u64s[0]
}

pub unsafe fn sift_r3_stg_check_ser_conflict_try(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 0;
    r.p[0] = rel;
    r.u32s[0] = INVALID_BLOCK_NUMBER;
    unsafe { bl_op(5, &mut r, err) }
}

pub unsafe fn sift_r3_stg_open_rel_for_del_try(
    relid: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 1;
    r.u32s[0] = relid;
    let st = unsafe { bl_op(5, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[1] };
    }
    st
}

pub unsafe fn sift_r3_stg_rel_close(rel: *mut c_void) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 10;
    r.p[0] = rel;
    unsafe { bl_fast(2, &mut r) };
}

pub unsafe fn sift_r3_stg_stage_rel_open_try(
    st_ptr: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let st = st_ptr.cast::<u8>();
        let relid_p = unsafe { st.add(STG_RELID).cast::<u32>() };
        let loc = unsafe { *st.add(STG_LOCATOR).cast::<CRelFileLocator>() };
        let try_open = |oid: u32| -> Result<*mut c_void, SiftError> {
            let mut r = SiftF2BlReq::default();
            r.i32s[0] = 2;
            r.i32s[1] = 3;
            r.u32s[0] = oid;
            unsafe { bl_op_res(5, &mut r)? };
            let rel = r.p[1];
            if !rel.is_null() {
                let mut rloc = CRelFileLocator::default();
                unsafe { stor_rel_info(rel, (&raw mut rloc).cast()) };
                if rloc != loc {
                    let mut cr = SiftF2BlReq::default();
                    cr.i32s[0] = 2;
                    cr.i32s[1] = 7;
                    cr.p[0] = rel;
                    unsafe { bl_op_res(5, &mut cr)? };
                    return Ok(ptr::null_mut());
                }
            }
            Ok(rel)
        };
        let mut rel = try_open(unsafe { *relid_p })?;
        if rel.is_null() {
            let mut fr = SiftF2BlReq::default();
            fr.i32s[0] = 2;
            fr.i32s[1] = 6;
            fr.u32s[1] = loc.spc_oid;
            fr.u32s[2] = loc.rel_number;
            unsafe { bl_op_res(5, &mut fr)? };
            unsafe { *relid_p = fr.u32s[0] };
            rel = try_open(fr.u32s[0])?;
        }
        unsafe { *out = rel };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_stg_quarantine_skips(rel: *mut c_void) -> bool {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 11;
    r.p[0] = rel;
    unsafe { bl_fast(2, &mut r) };
    r.i32s[2] != 0
}

pub unsafe fn sift_r3_stg_host_event_try(
    rel: *mut c_void,
    st: *mut c_void,
    ev: c_int,
    a: u32,
    b: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 20;
    r.i32s[2] = ev;
    r.p[0] = rel;
    r.p[1] = st;
    r.u32s[0] = a;
    r.u32s[1] = b;
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_stg_host_holds_in(st: *const c_void, lo: u64, hi: u64) -> bool {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 12;
    r.p[0] = st.cast_mut();
    r.u64s[0] = lo;
    r.u64s[1] = hi;
    unsafe { bl_fast(2, &mut r) };
    r.i32s[2] != 0
}

unsafe fn clone_opt_slice<T: Copy>(src: *const T, n: usize) -> Result<*const T, SiftError> {
    if src.is_null() || n == 0 {
        return Ok(ptr::null());
    }
    let p = scope_alloc(n * size_of::<T>(), false)?.cast::<T>();
    unsafe { ptr::copy_nonoverlapping(src, p, n) };
    Ok(p)
}

pub unsafe fn sift_r3_stg_alloc_new_try(
    rel: *mut c_void,
    spec_raw: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut cr = SiftF2BlReq::default();
        cr.i32s[0] = 2;
        cr.i32s[1] = 4;
        unsafe { bl_op_res(5, &mut cr)? };
        let route_stats = cr.p[1].cast::<u64>();
        let top_cx = unsafe { stor_globals().p[0] };
        let cx = unsafe { stor_mcxt_create(top_cx, c"sift stage".as_ptr(), 0)? };
        let old = unsafe { sift_r3_mcxt_current() };
        unsafe { sift_r3_mcxt_switch(cx) };
        let init_res = (|| -> Result<*mut c_void, SiftError> {
            let st_p = unsafe { stor_mcxt_alloc_zero(cx, 608)? };
            let st = st_p.cast::<u8>();
            let mut loc = CRelFileLocator::default();
            let ri = unsafe { stor_rel_info(rel, (&raw mut loc).cast()) };
            let mut row_src: c_int = 0;
            host_try(|eb| unsafe { sift_r3_l0_stage_row_source_try(rel, &mut row_src, eb) })?;
            let mut cl = SiftF2BlReq::default();
            cl.i32s[0] = 3;
            cl.i32s[1] = 4;
            cl.p[0] = cx;
            cl.p[1] = spec_raw.cast_mut();
            cl.p[2] = unsafe { st.add(STG_SPEC).cast() };
            unsafe { bl_op_res(5, &mut cl)? };
            let sp = unsafe { &*spec_raw.cast::<CPartSpec>() };
            let dst = unsafe { &mut *st.add(STG_SPEC).cast::<CPartSpec>() };
            let nc = sp.ncols.max(0) as usize;
            let ns = sp.nsort.max(0) as usize;
            dst.kinds = unsafe { clone_opt_slice(sp.kinds, nc)? };
            dst.sort_cols = if ns > 0 {
                unsafe { clone_opt_slice(sp.sort_cols, ns)? }
            } else {
                scope_alloc(size_of::<u16>(), true)?.cast::<u16>()
            };
            dst.hints = unsafe { clone_opt_slice(sp.hints, nc)? };
            dst.scales = unsafe { clone_opt_slice(sp.scales, nc)? };
            dst.key_leaf = unsafe { clone_opt_slice(sp.key_leaf, nc)? };
            dst.parent = unsafe { clone_opt_slice(sp.parent, nc)? };
            unsafe {
                *st.add(STG_CX).cast::<*mut c_void>() = cx;
                *st.add(STG_RELID).cast::<u32>() = ri.u32s[1];
                *st.add(STG_LOCATOR).cast::<CRelFileLocator>() = loc;
                *st.add(STG_ROW_SOURCE).cast::<c_int>() = row_src;
                *st.add(STG_TID_MIN).cast::<u64>() = u64::MAX;
                if !route_stats.is_null() {
                    *route_stats.add(6) += 1; // sift_route_stats.stages
                }
            }
            Ok(st_p)
        })();
        unsafe { sift_r3_mcxt_switch(old) };
        unsafe { *out = init_res? };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_stg_note_sub_scan() {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 8;
    unsafe { bl_fast(2, &mut r) };
}

pub unsafe fn sift_r3_stg_update_pool_ptr() -> *mut c_void {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 0;
    unsafe { bl_fast(2, &mut r) };
    r.p[0]
}

pub unsafe fn sift_r3_stg_update_pool_reset() {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 1;
    unsafe { bl_fast(2, &mut r) };
}

pub unsafe fn sift_r3_stg_update_pool_set_budget(b: usize) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 2;
    r.u64s[0] = b as u64;
    unsafe { bl_fast(2, &mut r) };
}

pub unsafe fn sift_r3_stg_bulk_when_loading_try(
    rel: *mut c_void,
    st_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let st = st_ptr.cast::<u8>();
        let bulk_rows = unsafe { *st.add(STG_BULK_ROWS).cast::<u32>() };
        let mem_bytes = unsafe { *st.add(STG_MEM_BYTES).cast::<u64>() };
        let total_rows = unsafe { *st.add(STG_TOTAL_ROWS).cast::<u64>() };
        let wm = unsafe { sift_r3_stg_work_mem_bytes() };
        if bulk_rows == 0 && mem_bytes >= wm && total_rows > 0 {
            let store = crate::f2::storage::store::store_open_impl(rel)?;
            let mut hr = crate::f2::storage::build::bl_pg::bl_req(3, 1, rel, ptr::null_mut());
            hr.i32s[2] = 3;
            hr.p[2] = store.cast();
            unsafe { bl_op_res(5, &mut hr)? };
            if hr.i32s[3] == SIFT_F2_HOST_INDEX {
                let budget = unsafe { sift_stage_bulk_budget() };
                let flush_rows = sift_batch_flush_rows(budget, mem_bytes / total_rows);
                unsafe { sift_stage_set_bulk(st_ptr, flush_rows, budget) };
            }
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_stg_push_active_snap_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 2;
    unsafe { bl_op(5, &mut r, err) }
}

pub unsafe fn sift_r3_stg_pop_active_snap() {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 13;
    unsafe { bl_fast(2, &mut r) };
}

/* ---- `l0_ffi/stage_flush.rs` & `stage_flush_orch.rs` hooks ---- */

pub unsafe fn sift_r3_sf_register_layout_cbs_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 5;
    unsafe { bl_op(5, &mut r, err) }
}

pub unsafe fn sift_r3_sf_is_serializable() -> bool {
    unsafe { stor_globals().i32s[3] != 0 }
}

pub unsafe fn sift_r3_sf_conflict_in_page_try(
    rel: *mut c_void,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 0;
    r.p[0] = rel;
    r.u32s[0] = blk;
    unsafe { bl_op(5, &mut r, err) }
}

pub unsafe fn sift_r3_sf_del_flush_aux(
    op: c_int,
    st: *mut c_void,
    delta: u64,
    xid_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        if op == 0 || op == 1 {
            unsafe { bl_phase_visit(2, 5) };
            if op == 1 && !xid_out.is_null() {
                let mut r = crate::f2::storage::build::bl_pg::bl_req(
                    2,
                    8,
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                unsafe { bl_op_res(5, &mut r)? };
                unsafe { *xid_out = r.u32s[0] };
            }
        } else if op == 2 {
            let mut r = crate::f2::storage::build::bl_pg::bl_req(3, 0, st, ptr::null_mut());
            unsafe { bl_op_res(5, &mut r)? };
        } else if op == 3 {
            let mut r =
                crate::f2::storage::build::bl_pg::bl_req(3, 6, ptr::null_mut(), ptr::null_mut());
            r.u64s[0] = delta;
            unsafe { bl_op_res(5, &mut r)? };
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_sf_release_rb_wide(rel: *mut c_void, rb_raw: *mut c_void) {
    if rb_raw.is_null() {
        return;
    }
    let rb = unsafe { &*rb_raw.cast::<CRowBuf>() };
    if rb.n <= 0 || rb.tag.is_null() {
        return;
    }
    let Ok(store) = crate::f2::storage::store::store_open_impl(rel) else {
        return;
    };
    if unsafe { stor_store_info(store.cast(), 0).i32s[3] } == 0 {
        return;
    }
    #[repr(C)]
    struct ExtVec {
        ext: *mut CExtent,
        n: c_int,
        cap: c_int,
    }
    let Ok(store) = crate::f2::storage::store::store_open_impl(rel) else {
        return;
    };
    let mut ev = ExtVec {
        ext: ptr::null_mut(),
        n: 0,
        cap: 0,
    };
    let mut ok = true;
    for row in 0..rb.n {
        let mut r = SiftF2StorReq::default();
        r.i32s[0] = 0;
        r.i32s[1] = row;
        r.p[0] = rel;
        r.p[1] = rb_raw;
        r.p[2] = (&raw mut ev).cast();
        r.p[4] = store.cast();
        if unsafe { st_op_res(3, &mut r) }.is_err() {
            ok = false;
            break;
        }
    }
    if ok && ev.n > 0 {
        let exts = unsafe {
            core::slice::from_raw_parts(ev.ext.cast::<sift_abi::ffi::CSiftExtent>(), ev.n as usize)
        };
        if release_inner(rel, exts, 0).is_err() {
            ok = false;
        }
    }
    if !ok {
        let mut loc = CRelFileLocator::default();
        unsafe {
            stor_rel_info(rel, (&raw mut loc).cast());
            sift_fsm_note_orphans((&raw const loc).cast());
        }
    }
    if !ev.ext.is_null() {
        unsafe { sift_host_free(ev.ext.cast()) };
    }
    // Clear wide tags/payloads on `rb` so subsequent teardown won't double-release.
    for col in 0..rb.ncols.max(0) as usize {
        let tags = unsafe { *rb.tag.add(col) };
        if tags.is_null() {
            continue;
        }
        let xpay_col = if rb.xpay.is_null() {
            ptr::null_mut()
        } else {
            unsafe { *rb.xpay.add(col) }
        };
        let xplen_col = if rb.xplen.is_null() {
            ptr::null_mut()
        } else {
            unsafe { *rb.xplen.add(col) }
        };
        for row in 0..rb.n.max(0) as usize {
            if unsafe { *tags.add(row) } == 3 {
                unsafe {
                    *tags.add(row) = 0;
                    if !xpay_col.is_null() {
                        *xpay_col.add(row) = ptr::null();
                    }
                    if !xplen_col.is_null() {
                        *xplen_col.add(row) = 0;
                    }
                }
            }
        }
    }
}

pub unsafe fn sift_r3_sf_spill_wide_try(
    rel: *mut c_void,
    rb: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let store = crate::f2::storage::store::store_open_impl(rel)?;
        let mut r = crate::f2::storage::build::bl_pg::bl_req(3, 1, rel, rb);
        r.p[2] = store.cast();
        unsafe { bl_op_res(5, &mut r) }
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_sf_test_route_moved() -> bool {
    unsafe { bl_dsm_fail(c"stage_route_moved") }
}

pub unsafe fn sift_r3_sf_note_direct_l1() {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 5;
    unsafe { bl_fast(2, &mut r) };
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_sf_manifest_commit_add_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    d: *const CPartDesc,
    key_sig: u32,
    committed_out: *mut bool,
    is_table_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *committed_out = false;
        *is_table_out = stor_rel_info(rel, ptr::null_mut()).i32s[2] != RELKIND_INDEX;
    }
    let mut edit = unsafe { core::mem::zeroed::<CSiftManifestEdit>() };
    edit.part_id = part_id;
    edit.key_lo = key_lo;
    edit.add_parts = d.cast();
    edit.nadd = 1;
    edit.key_sig = key_sig;
    edit.committed = committed_out;
    let res = commit_many_inner(rel, &edit, 1).map(|_| ());
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_sf_href_stage_values_try(
    rel: *mut c_void,
    dst_rb: *mut c_void,
    src_rb: *const c_void,
    next_inout: *mut c_int,
    budget: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_l0h_href_stage_values_try(rel, dst_rb, src_rb, next_inout, budget, err) }
}

pub unsafe fn sift_r3_sf_post_part_flushed_try(
    rel: *mut c_void,
    comp: bool,
    subs: *const u32,
    cnts: *const c_int,
    nruns: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let store = crate::f2::storage::store::store_open_impl(rel)?;
        let mut r1 = crate::f2::storage::build::bl_pg::bl_req(3, 1, rel, ptr::null_mut());
        r1.i32s[2] = 1;
        r1.p[2] = store.cast();
        unsafe { bl_op_res(5, &mut r1)? };
        let mut r2 = crate::f2::storage::build::bl_pg::bl_req(3, 2, rel, subs.cast_mut().cast());
        r2.i32s[2] = i32::from(comp);
        r2.i32s[3] = nruns;
        r2.p[2] = cnts.cast_mut().cast();
        unsafe { bl_op_res(5, &mut r2)? };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_sf_on_stage_written_try(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let store = crate::f2::storage::store::store_open_impl(rel)?;
        let mut r = crate::f2::storage::build::bl_pg::bl_req(3, 1, rel, ptr::null_mut());
        r.i32s[2] = 2;
        r.p[2] = store.cast();
        unsafe { bl_op_res(5, &mut r) }
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_sf_split_lock_try(
    rel: *mut c_void,
    lock: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 3;
    r.i32s[1] = 5;
    r.i32s[2] = i32::from(lock);
    r.p[0] = rel;
    unsafe { bl_op(5, &mut r, err) }
}

pub unsafe fn sift_r3_sf_note_flushes_try(
    rel: *mut c_void,
    entries: *const CSiftPartitionEntry,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 3;
    r.i32s[1] = 3;
    r.i32s[2] = n;
    r.p[0] = rel;
    r.p[1] = entries.cast_mut().cast();
    unsafe { bl_op(5, &mut r, err) }
}

pub unsafe fn sift_r3_sf_maint_here_available() -> bool {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 6;
    unsafe { bl_fast(2, &mut r) };
    r.i32s[2] != 0
}

pub unsafe fn sift_r3_sf_phase_visit(which: c_int) {
    unsafe { bl_phase_visit(2, which) };
}

pub unsafe fn sift_r3_sf_note_stage_flush(any: bool) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 7;
    r.i32s[2] = i32::from(any);
    unsafe { bl_fast(2, &mut r) };
}
