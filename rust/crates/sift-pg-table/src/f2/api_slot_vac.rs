use crate::f2::api_dml_scan::item_ptr_bound_pack;
use crate::leaf::slot_fetch::fetch_rel;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::handles::FormDataPgAttribute;
use sift_pg_core::sys::common::CFullTransactionId;
/* ---- lazy TupleTableSlot ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_slot_patch_datum(
    store: *const crate::types::CSiftF2Store,
    att: *mut FormDataPgAttribute,
    kind: c_int,
    scale: u8,
    patch: *const sift_pg_base::abi::CSiftColDeltaPatch,
    cx: *mut sift_abi::HostMemCtx,
) -> usize {
    unsafe {
        crate::common::tbl_pg_out(ptr::null_mut(), 0usize, |out| {
            crate::f2::slot_fetch::sift_rs_f2_slot_patch_datum(
                store,
                att.cast(),
                kind,
                scale,
                patch.cast(),
                cx.cast(),
                out,
            )
        })
    }
}
pub unsafe extern "C" fn sift_f2_slot_getattr_single(
    slot: *mut sift_abi::HostSlot,
    attnum: c_int,
    isnull: *mut bool,
) -> usize {
    unsafe {
        crate::common::tbl_pg_out(ptr::null_mut(), 0usize, |out| {
            crate::leaf::slot_fetch::sl_getattr_single_try(slot.cast(), attnum, isnull, out)
        })
    }
}
/* ---- index / point fetch ---- */
pub unsafe extern "C" fn sift_tbl_f2_index_fetch_begin_rs(
    rel: *mut sift_abi::HostRel,
) -> *mut sift_abi::handles::IndexFetchTableData {
    unsafe {
        crate::common::tbl_pg_out(rel, ptr::null_mut(), |out| {
            crate::leaf::slot_fetch::ft_index_begin_try(rel, core::ptr::from_mut(out).cast())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_index_fetch_reset(
    data: *mut sift_abi::handles::IndexFetchTableData,
) {
    unsafe {
        let rel = fetch_rel(data.cast());
        crate::common::tbl_pg_void(rel.cast(), || {
            crate::leaf::slot_fetch::ft_index_reset_try(data.cast())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_index_fetch_end(
    data: *mut sift_abi::handles::IndexFetchTableData,
) {
    unsafe {
        let rel = fetch_rel(data.cast());
        crate::common::tbl_pg_void(rel.cast(), || {
            crate::leaf::slot_fetch::ft_index_end_try(data.cast())
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_fetch_filter_page(
    data: *mut sift_abi::handles::IndexFetchTableData,
    snap: *mut sift_abi::HostSnap,
    vblock: u32,
    offmask: *mut u64,
) -> c_int {
    unsafe {
        let rel = fetch_rel(data.cast());
        crate::common::tbl_pg_out(rel.cast(), 0, |out| {
            crate::leaf::slot_fetch::ft_filter_page_try(
                data.cast(),
                snap.cast(),
                vblock,
                offmask,
                out,
            )
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_index_fetch_tuple(
    scan: *mut sift_abi::handles::IndexFetchTableData,
    tid: *const CItemPointerData,
    snap: *mut sift_abi::HostSnap,
    slot: *mut sift_abi::HostSlot,
    call_again: *mut bool,
    all_dead: *mut bool,
) -> bool {
    unsafe {
        let rel = fetch_rel(scan.cast());
        let packed = item_ptr_bound_pack(*tid);
        crate::common::tbl_pg_out(rel.cast(), false, |out| {
            crate::f2::slot_fetch::sift_rs_tbl_f2_index_fetch_tuple(
                scan.cast(),
                packed,
                snap,
                slot,
                call_again,
                all_dead,
                out,
            )
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_fetch_order(
    scan: *mut sift_abi::handles::IndexFetchTableData,
    tid: *const CItemPointerData,
) -> u64 {
    unsafe {
        let rel = fetch_rel(scan.cast());
        let packed = item_ptr_bound_pack(*tid);
        crate::common::tbl_pg_out(rel.cast(), 0u64, |out| {
            crate::leaf::slot_fetch::ft_fetch_order_try(scan.cast(), packed, out)
        })
    }
}
pub unsafe fn sift_tbl_f2_store_locked_row(
    rel: *mut sift_abi::HostRel,
    store: *mut crate::types::CSiftF2Store,
    loc: *mut c_void,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::f2::slot_fetch::sift_rs_tbl_f2_store_locked_row(rel, store, loc, slot, out)
        })
    }
}
/* ---- vacuum & vacuum runs ---- */
pub unsafe fn sift_vac_needs_compaction(
    d: *const c_void,
    target: CFullTransactionId,
    dead_scale: f64,
    keep_dead: bool,
) -> bool {
    unsafe {
        crate::f2::vacuum::sift_rs_vac_needs_compaction(d, target.value, dead_scale, keep_dead)
    }
}
pub use crate::f2::vacuum::sift_rs_vac_part_mem as sift_vac_part_mem;
pub fn sift_vac_cutoff_fx(next: CFullTransactionId, xid: u32) -> CFullTransactionId {
    CFullTransactionId {
        value: crate::f2::vacuum::sift_rs_vac_cutoff_fx(next.value, xid),
    }
}
pub unsafe extern "C" fn sift_tbl_f2_vacuum_dead_tids(
    vc: *mut crate::leaf::vac::VacCtx,
    tids: *const u64,
    ntids: u32,
) {
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || {
            crate::leaf::vac::vac_dead_tids_try(vc, tids, ntids)
        })
    }
}
pub unsafe fn sift_vac_stage_run_c(
    rel: *mut sift_abi::HostRel,
    ctx: *mut c_void,
    left: *mut u64,
    plan: *mut bool,
    deferred: *mut bool,
) -> bool {
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::f2::vacuum::sift_rs_vac_stage_run(ctx, left, plan, deferred, out)
        })
    }
}
pub unsafe fn sift_vac_settle_run_c(
    rel: *mut sift_abi::HostRel,
    ctx: *mut c_void,
    keep_dead: bool,
    left: *mut u64,
) -> bool {
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::f2::vacuum::sift_rs_vac_settle_run(ctx, keep_dead, left, out)
        })
    }
}
pub unsafe fn sift_tbl_f2_vacuum_run_c(rel: *mut sift_abi::HostRel, ctx: *mut c_void) {
    unsafe { crate::common::tbl_pg_void(rel, || crate::f2::vacuum::sift_rs_tbl_f2_vacuum_run(ctx)) }
}
pub unsafe fn sift_vac_runs_finish_rs(
    pool: *mut c_void,
    file0: *mut c_void,
    file1: *mut c_void,
    runs_n: u32,
    by_key: bool,
    mixed: bool,
    item_size: usize,
) -> *mut c_void {
    unsafe {
        crate::common::tbl_pg_out(ptr::null_mut(), ptr::null_mut(), |out| {
            crate::f2::vac_dml_scan::sift_rs_f2_vac_runs_finish(
                crate::f2::vac_dml_scan::SiftRsF2VacRunsFinishArgs {
                    pool,
                    file0,
                    file1,
                    runs_n,
                    by_key,
                    mixed,
                    item_size,
                    out,
                },
            )
        })
    }
}
