use crate::abi::consts::SIFT_F2_HOST_INDEX;
use crate::c::sift_host_free;
use crate::f2::consts::RELKIND_INDEX;
use crate::f2::manifest::fsm::rt_release::release_inner;
use crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::manifest::mf::rt_write::manifest_commit_inner;
use crate::f2::storage::abi::base::{CExtent, CPartDesc, CRelFileLocator};
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::build::bl::{BuildRuntime, StageRows, bl_dsm_fail, bl_phase_visit};
use crate::f2::storage::build::du::unit_to_status;
use crate::f2::storage::common::scope_alloc;
use crate::f2::storage::l0::ops::href_fetch::sift_r3_l0h_href_stage_values_try;
use crate::f2::storage::l0::ops::pg::l0::sift_r3_l0_stage_row_source_try;
use crate::f2::storage::l0::ops::stage_exports::{sift_stage_bulk_budget, sift_stage_set_bulk};
use crate::f2::storage::l0::rowbuf::{CPartSpec, CRowBuf};
use crate::f2::storage::root::entry::sift_batch_flush_rows;
use crate::f2::storage::root::stor::{
    PartitionTier, stor_globals, stor_mcxt_alloc_zero, stor_mcxt_create, stor_rel_info,
    stor_store_info,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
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
    let mut r = sift_pg_base::req!(BuildRuntime; kind: 1, mode: 16);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_stg_work_mem_bytes() -> u64 {
    let mut r = sift_pg_base::req!(BuildRuntime; kind: 1, mode: 9);
    unsafe { r.inspect() };
    r.value
}
pub unsafe fn sift_r3_stg_check_ser_conflict_try(
    rel: *mut HostRel,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows {
        oid: INVALID_BLOCK_NUMBER,
        ..StageRows::new(2, 0, rel.cast())
    };
    unsafe { r.flush(err) }
}
pub unsafe fn sift_r3_stg_open_rel_for_del_try(
    relid: u32,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = sift_pg_base::req!(StageRows; kind: 2, mode: 1, oid: relid);
    let st = unsafe { r.flush(err) };
    if st == SiftStatus::Ok {
        *out = r.rows;
    }
    st
}
pub unsafe fn sift_r3_stg_rel_close(rel: *mut HostRel) {
    let mut r = sift_pg_base::req!(BuildRuntime; kind: 1, mode: 10, state: rel.cast());
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_stg_stage_rel_open_try(
    st_ptr: *mut sift_abi::HostTransactionStage,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let st = st_ptr.cast::<u8>();
        let relid_p = unsafe { st.add(STG_RELID).cast::<u32>() };
        let loc = unsafe { *st.add(STG_LOCATOR).cast::<CRelFileLocator>() };
        let try_open = |oid: u32| -> Result<*mut c_void, SiftError> {
            let mut r = sift_pg_base::req!(StageRows; kind: 2, mode: 3, oid: oid);
            unsafe { r.flush_result()? };
            let rel = r.rows;
            if !rel.is_null() {
                let mut rloc = CRelFileLocator::default();
                unsafe { stor_rel_info(rel.cast(), (&raw mut rloc).cast()) };
                if rloc != loc {
                    let mut cr = StageRows::new(2, 7, rel.cast());
                    unsafe { cr.flush_result()? };
                    return Ok(ptr::null_mut());
                }
            }
            Ok(rel)
        };
        let mut rel = try_open(unsafe { *relid_p })?;
        if rel.is_null() {
            let mut fr = sift_pg_base::req!(StageRows; kind: 2, mode: 6);
            fr.block = loc.spc_oid;
            fr.part_id = loc.rel_number;
            unsafe { fr.flush_result()? };
            unsafe { *relid_p = fr.oid };
            rel = try_open(fr.oid)?;
        }
        *out = rel;
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}
pub unsafe fn sift_r3_stg_quarantine_skips(rel: *mut HostRel) -> bool {
    let mut r = sift_pg_base::req!(BuildRuntime; kind: 1, mode: 11, state: rel.cast());
    unsafe { r.inspect() };
    r.result_code != 0
}
pub unsafe fn sift_r3_stg_host_event_try(
    rel: *mut HostRel,
    st: *mut sift_abi::HostTransactionStage,
    ev: c_int,
    a: u32,
    b: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows {
        result_code: ev,
        rows: st.cast(),
        oid: a,
        block: b,
        ..StageRows::new(4, 20, rel.cast())
    };
    unsafe { r.append(err) }
}
pub unsafe fn sift_r3_stg_host_holds_in(
    st: *const sift_abi::HostTransactionStage,
    lo: u64,
    hi: u64,
) -> bool {
    let mut r = sift_pg_base::req!(BuildRuntime; kind: 1, mode: 12, state: st.cast_mut().cast(), value: lo, size: hi);
    unsafe { r.inspect() };
    r.result_code != 0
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
    rel: *mut HostRel,
    spec_raw: *const CPartSpec,
    out: *mut *mut sift_abi::HostTransactionStage,
) -> Result<(), SiftError> {
    (|| -> Result<(), SiftError> {
        let mut cr = sift_pg_base::req!(StageRows; kind: 2, mode: 4);
        unsafe { cr.flush_result()? };
        let route_stats = cr.rows.cast::<u64>();
        let top_cx = { stor_globals().relation };
        let cx = unsafe { stor_mcxt_create(top_cx.cast(), c"sift stage".as_ptr(), 0)? };
        let old = unsafe { sift_r3_mcxt_current() };
        unsafe { sift_r3_mcxt_switch(cx) };
        let init_res = (|| -> Result<*mut c_void, SiftError> {
            let st_p = unsafe { stor_mcxt_alloc_zero(cx, 608)? };
            let st = st_p.cast::<u8>();
            let mut loc = CRelFileLocator::default();
            let ri = unsafe { stor_rel_info(rel, (&raw mut loc).cast()) };
            let mut row_src: c_int = 0;
            unsafe { sift_r3_l0_stage_row_source_try(rel, &mut row_src) }?;
            let mut cl = StageRows {
                kind: 3,
                mode: 4,
                relation: cx.cast(),
                rows: spec_raw.cast_mut().cast(),
                page: (unsafe { st.add(STG_SPEC) }).cast(),
                ..Default::default()
            };
            unsafe { cl.flush_result()? };
            let sp = unsafe { &*spec_raw };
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
                *st.add(STG_CX).cast::<*mut c_void>() = cx.cast();
                *st.add(STG_RELID).cast::<u32>() = ri.block;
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
        unsafe { *out = init_res?.cast() };
        Ok(())
    })()
}
pub unsafe fn sift_r3_stg_note_sub_scan() {
    let mut r = sift_pg_base::req!(BuildRuntime; kind: 1, mode: 8);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_stg_update_pool_ptr() -> *mut c_void {
    let mut r = sift_pg_base::req!(BuildRuntime; kind: 2);
    unsafe { r.inspect() };
    r.state
}
pub unsafe fn sift_r3_stg_update_pool_reset() {
    let mut r = sift_pg_base::req!(BuildRuntime; kind: 2, mode: 1);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_stg_update_pool_set_budget(b: usize) {
    let mut r = sift_pg_base::req!(BuildRuntime; kind: 2, mode: 2, value: b as u64);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_stg_bulk_when_loading_try(
    rel: *mut HostRel,
    st_ptr: *mut sift_abi::HostTransactionStage,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let st = st_ptr.cast::<u8>();
        let (bulk_rows, mem_bytes, total_rows) = unsafe {
            (
                *st.add(STG_BULK_ROWS).cast::<u32>(),
                *st.add(STG_MEM_BYTES).cast::<u64>(),
                *st.add(STG_TOTAL_ROWS).cast::<u64>(),
            )
        };
        let wm = unsafe { sift_r3_stg_work_mem_bytes() };
        if bulk_rows == 0 && mem_bytes >= wm && total_rows > 0 {
            let store = crate::f2::storage::store::store_open_impl(rel)?;
            let mut hr = StageRows::new(3, 1, rel.cast());
            hr.result_code = 3;
            hr.page = store.cast();
            unsafe { hr.flush_result()? };
            if hr.count == SIFT_F2_HOST_INDEX {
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
    let mut r = sift_pg_base::req!(StageRows; kind: 2, mode: 2);
    unsafe { r.flush(err) }
}
pub unsafe fn sift_r3_stg_pop_active_snap() {
    let mut r = sift_pg_base::req!(BuildRuntime; kind: 1, mode: 13);
    unsafe { r.inspect() };
}
/* ---- `l0_ffi/stage_flush.rs` & `stage_flush_orch.rs` hooks ---- */
pub unsafe fn sift_r3_sf_register_layout_cbs_try() -> Result<(), SiftError> {
    let mut r = sift_pg_base::req!(StageRows; kind: 2, mode: 5);
    unsafe { r.flush_result() }
}
pub unsafe fn sift_r3_sf_is_serializable() -> bool {
    stor_globals().count != 0
}
pub unsafe fn sift_r3_sf_conflict_in_page_try(
    rel: *mut HostRel,
    blk: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows {
        oid: blk,
        ..StageRows::new(2, 0, rel.cast())
    };
    unsafe { r.flush(err) }
}
pub unsafe fn sift_r3_sf_del_flush_aux(
    op: c_int,
    st: *mut sift_abi::HostTransactionStage,
    delta: u64,
    xid_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        if op == 0 || op == 1 {
            unsafe { bl_phase_visit(2, 5) };
            if op == 1 && !xid_out.is_null() {
                let mut r = sift_pg_base::req!(StageRows; kind: 2, mode: 8);
                unsafe { r.flush_result()? };
                unsafe { *xid_out = r.oid };
            }
        } else if op == 2 {
            let mut r = StageRows::new(3, 0, st.cast());
            unsafe { r.flush_result()? };
        } else if op == 3 {
            let mut r = sift_pg_base::req!(StageRows; kind: 3, mode: 6);
            r.value = delta;
            unsafe { r.flush_result()? };
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}
pub unsafe fn sift_r3_sf_release_rb_wide(
    rel: *mut HostRel,
    rb_raw: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
) {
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
    if unsafe { stor_store_info(store.cast(), 0).count } == 0 {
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
        let mut r = PartitionTier {
            partition: rb_raw.cast(),
            data: (&raw mut ev).cast(),
            ..PartitionTier::new(0, row, rel.cast())
        };
        r.target = store.cast();
        if unsafe { r.partition_result() }.is_err() {
            ok = false;
            break;
        }
    }
    if ok && ev.n > 0 {
        let exts = unsafe { core::slice::from_raw_parts(ev.ext, ev.n as usize) };
        if release_inner(rel, exts, 0).is_err() {
            ok = false;
        }
    }
    if !ok {
        let mut loc = CRelFileLocator::default();
        unsafe {
            stor_rel_info(rel, (&raw mut loc).cast());
            sift_fsm_note_orphans((&raw const loc));
        }
    }
    if !ev.ext.is_null() {
        unsafe { sift_host_free(ev.ext) };
    }
    for (col, &tags) in unsafe { sift_pg_base::guard::opt_slice(rb.tag, rb.ncols.max(0) as usize) }
        .iter()
        .enumerate()
    {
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
    rel: *mut HostRel,
    rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let store = crate::f2::storage::store::store_open_impl(rel)?;
        let mut r = StageRows {
            rows: rb.cast(),
            ..StageRows::new(3, 1, rel.cast())
        };
        r.page = store.cast();
        unsafe { r.flush_result() }
    })();
    unsafe { unit_to_status(res, err) }
}
pub unsafe fn sift_r3_sf_test_route_moved() -> bool {
    unsafe { bl_dsm_fail(c"stage_route_moved") }
}
pub unsafe fn sift_r3_sf_note_direct_l1() {
    let mut r = sift_pg_base::req!(BuildRuntime; kind: 1, mode: 5);
    unsafe { r.inspect() };
}
#[derive(Debug)]
pub struct SiftR3SfManifestCommitAddTryArgs<'a0, 'a1> {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub d: *const CPartDesc,
    pub key_sig: u32,
    pub committed_out: &'a0 mut bool,
    pub is_table_out: &'a1 mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_sf_manifest_commit_add_try(
    SiftR3SfManifestCommitAddTryArgs {
        rel,
        part_id,
        key_lo,
        d,
        key_sig,
        committed_out,
        is_table_out,
        err,
    }: SiftR3SfManifestCommitAddTryArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        *committed_out = false;
        *is_table_out = stor_rel_info(rel, ptr::null_mut()).result_code != RELKIND_INDEX;
    }
    let mut edit = unsafe { core::mem::zeroed::<CSiftManifestEdit>() };
    edit.part_id = part_id;
    edit.key_lo = key_lo;
    edit.add_parts = d.cast();
    edit.nadd = 1;
    edit.key_sig = key_sig;
    edit.committed = committed_out;
    let res = manifest_commit_inner(rel, &edit).map(|_| ());
    unsafe { unit_to_status(res, err) }
}
pub unsafe fn sift_r3_sf_href_stage_values_try(
    rel: *mut HostRel,
    dst_rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    src_rb: *const crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    next_inout: &mut c_int,
    budget: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_l0h_href_stage_values_try(rel, dst_rb, src_rb, next_inout, budget, &mut *err) }
}
pub unsafe fn sift_r3_sf_post_part_flushed_try(
    rel: *mut HostRel,
    comp: bool,
    subs: *const u32,
    cnts: *const c_int,
    nruns: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let store = crate::f2::storage::store::store_open_impl(rel)?;
        let mut r1 = StageRows::new(3, 1, rel.cast());
        r1.result_code = 1;
        r1.page = store.cast();
        unsafe { r1.flush_result()? };
        let mut r2 = StageRows {
            rows: subs.cast_mut().cast(),
            ..StageRows::new(3, 2, rel.cast())
        };
        r2.result_code = i32::from(comp);
        r2.count = nruns;
        r2.page = cnts.cast_mut().cast();
        unsafe { r2.flush_result()? };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}
pub unsafe fn sift_r3_sf_on_stage_written_try(
    rel: *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let store = crate::f2::storage::store::store_open_impl(rel)?;
        let mut r = StageRows::new(3, 1, rel.cast());
        r.result_code = 2;
        r.page = store.cast();
        unsafe { r.flush_result() }
    })();
    unsafe { unit_to_status(res, err) }
}
pub unsafe fn sift_r3_sf_split_lock_try(
    rel: *mut HostRel,
    lock: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows {
        result_code: i32::from(lock),
        ..StageRows::new(3, 5, rel.cast())
    };
    unsafe { r.flush(err) }
}
pub unsafe fn sift_r3_sf_note_flushes_try(
    rel: *mut HostRel,
    entries: *const CSiftPartitionEntry,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StageRows {
        result_code: n,
        rows: entries.cast_mut().cast(),
        ..StageRows::new(3, 3, rel.cast())
    };
    unsafe { r.flush(err) }
}
pub unsafe fn sift_r3_sf_maint_here_available() -> bool {
    let mut r = sift_pg_base::req!(BuildRuntime; kind: 1, mode: 6);
    unsafe { r.inspect() };
    r.result_code != 0
}
pub unsafe fn sift_r3_sf_phase_visit(which: c_int) {
    unsafe { bl_phase_visit(2, which) };
}
pub unsafe fn sift_r3_sf_note_stage_flush(any: bool) {
    let mut r = sift_pg_base::req!(BuildRuntime; kind: 1, mode: 7, result_code: i32::from(any));
    unsafe { r.inspect() };
}
