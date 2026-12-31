use crate::f2::api_dml_scan::item_ptr_bound_pack;
use crate::leaf::slot_fetch::fetch_rel;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::handles::FormDataPgAttribute;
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
            crate::leaf::slot_fetch::ft_filter_page_try(data.cast(), snap.cast(), vblock, offmask, out)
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
