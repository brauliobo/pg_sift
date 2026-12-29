use crate::f2::api_dml_scan::item_ptr_bound_pack;
use crate::leaf::slot_fetch::fetch_rel;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::handles::FormDataPgAttribute;
use sift_pg_core::sys::common::CFullTransactionId;
macro_rules! slot_vac_tramp {
    (out $($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),* $(,)?) [rel = $rel:expr] -> ($ret:ty, $def:expr) => |$out:ident| $body:expr;)*) => {
        $(
            $(#[$attr])*
            pub unsafe extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: caller passes valid relation/fetch/slot handles.
                unsafe { crate::common::tbl_pg_out($rel, $def, |$out| $body) }
            }
        )*
    };
    (void $($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),* $(,)?) [rel = $rel:expr] => $body:expr;)*) => {
        $(
            $(#[$attr])*
            pub unsafe extern "C" fn $name($($arg: $ty),*) {
                // SAFETY: caller passes valid relation/fetch handles.
                unsafe { crate::common::tbl_pg_void($rel, || $body) }
            }
        )*
    };
}

slot_vac_tramp! { out
    #[unsafe(no_mangle)]
    sift_f2_slot_patch_datum(store: *const crate::types::CSiftF2Store, att: *mut FormDataPgAttribute, kind: c_int, scale: u8, patch: *const sift_pg_base::abi::CSiftColDeltaPatch, cx: *mut sift_abi::HostMemCtx) [rel = ptr::null_mut()] -> (usize, 0usize) => |out| crate::f2::slot_fetch::sift_rs_f2_slot_patch_datum(store, att.cast(), kind, scale, patch.cast(), cx.cast(), out);
    sift_f2_slot_getattr_single(slot: *mut sift_abi::HostSlot, attnum: c_int, isnull: *mut bool) [rel = ptr::null_mut()] -> (usize, 0usize) => |out| crate::leaf::slot_fetch::sl_getattr_single_try(slot.cast(), attnum, isnull, out);
}

slot_vac_tramp! { void
    #[unsafe(no_mangle)]
    sift_tbl_f2_index_fetch_reset(data: *mut sift_abi::handles::IndexFetchTableData) [rel = fetch_rel(data.cast()).cast()] => crate::leaf::slot_fetch::ft_index_reset_try(data.cast());
    #[unsafe(no_mangle)]
    sift_tbl_f2_index_fetch_end(data: *mut sift_abi::handles::IndexFetchTableData) [rel = fetch_rel(data.cast()).cast()] => crate::leaf::slot_fetch::ft_index_end_try(data.cast());
    sift_tbl_f2_vacuum_dead_tids(vc: *mut crate::leaf::vac::VacCtx, tids: *const u64, ntids: u32) [rel = ptr::null_mut()] => crate::leaf::vac::vac_dead_tids_try(vc, tids, ntids);
}

pub unsafe extern "C" fn sift_tbl_f2_index_fetch_begin_rs(
    rel: *mut sift_abi::HostRel,
) -> *mut sift_abi::handles::IndexFetchTableData {
    // SAFETY: caller passes valid relation handle.
    unsafe {
        crate::common::tbl_pg_out(rel, ptr::null_mut(), |out| {
            crate::leaf::slot_fetch::ft_index_begin_try(rel, core::ptr::from_mut(out).cast())
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_fetch_filter_page(
    data: *mut sift_abi::handles::IndexFetchTableData,
    snap: *mut sift_abi::HostSnap,
    vblock: u32,
    offmask: *mut u64,
) -> c_int {
    // SAFETY: caller passes valid fetch data, snapshot, and offmask.
    unsafe {
        crate::common::tbl_pg_out(fetch_rel(data.cast()).cast(), 0, |out| {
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
    // SAFETY: caller passes valid fetch scan, tid, snapshot, and slot.
    unsafe {
        crate::common::tbl_pg_out(fetch_rel(scan.cast()).cast(), false, |out| {
            crate::f2::slot_fetch::sift_rs_tbl_f2_index_fetch_tuple(
                scan.cast(),
                item_ptr_bound_pack(*tid),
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
    // SAFETY: caller passes valid fetch scan and tid pointer.
    unsafe {
        crate::common::tbl_pg_out(fetch_rel(scan.cast()).cast(), 0u64, |out| {
            crate::leaf::slot_fetch::ft_fetch_order_try(scan.cast(), item_ptr_bound_pack(*tid), out)
        })
    }
}

pub unsafe fn sift_tbl_f2_store_locked_row(
    rel: *mut sift_abi::HostRel,
    store: *mut crate::types::CSiftF2Store,
    loc: *mut c_void,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    // SAFETY: caller passes valid relation, store, locator, and slot pointers.
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::f2::slot_fetch::sift_rs_tbl_f2_store_locked_row(rel, store, loc, slot, out)
        })
    }
}
pub unsafe fn sift_vac_needs_compaction(
    d: *const c_void,
    target: CFullTransactionId,
    dead_scale: f64,
    keep_dead: bool,
) -> bool {
    // SAFETY: caller passes valid part descriptor pointer.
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
pub unsafe fn sift_vac_stage_run_c(
    rel: *mut sift_abi::HostRel,
    ctx: *mut c_void,
    left: *mut u64,
    plan: *mut bool,
    deferred: *mut bool,
) -> bool {
    // SAFETY: caller passes valid relation and vacuum stage context.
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
    // SAFETY: caller passes valid relation and vacuum settle context.
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::f2::vacuum::sift_rs_vac_settle_run(ctx, keep_dead, left, out)
        })
    }
}
pub unsafe fn sift_tbl_f2_vacuum_run_c(rel: *mut sift_abi::HostRel, ctx: *mut c_void) {
    // SAFETY: caller passes valid relation and vacuum context.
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
    // SAFETY: caller passes valid vacuum runs pool and file handles.
    unsafe {
        crate::common::tbl_pg_val(ptr::null_mut(), || {
            crate::f2::vac_dml_scan::sift_rs_f2_vac_runs_finish(
                pool,
                [file0, file1],
                runs_n,
                by_key,
                mixed,
                item_size,
            )
        })
    }
}
