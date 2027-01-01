use crate::f2::api_dml_scan::item_ptr_bound_pack;
use crate::leaf::slot_fetch::fetch_rel;
use core::ffi::c_int;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::handles::FormDataPgAttribute;
use sift_pg_base::pg::McxtOps;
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
    sift_f2_slot_patch_datum(store: *const crate::types::CSiftF2Store, att: *mut FormDataPgAttribute, kind: c_int, scale: u8, patch: *const sift_pg_base::abi::CSiftColDeltaPatch, cx: *mut sift_abi::HostMemCtx) [rel = ptr::null_mut()] -> (usize, 0usize) => |out| { *out = crate::leaf::slot_fetch::patch_datum(&*store, &*att, kind, scale, &*patch.cast(), sift_pg_base::pg::McxtRef::from_raw(cx))?; Ok(()) };
    sift_f2_slot_getattr_single(slot: *mut sift_abi::HostSlot, attnum: c_int, isnull: *mut bool) [rel = ptr::null_mut()] -> (usize, 0usize) => |out| { (*out, *isnull) = crate::leaf::slot_fetch::sl_getattr_single_try(&*slot, attnum)?; Ok(()) };
}

slot_vac_tramp! { void
    #[unsafe(no_mangle)]
    sift_tbl_f2_index_fetch_reset(data: *mut sift_pg_sys::pg::IndexFetchTableData) [rel = fetch_rel(data.cast()).cast()] => crate::leaf::slot_fetch::ft_index_reset_try(&mut *data.cast());
    #[unsafe(no_mangle)]
    sift_tbl_f2_index_fetch_end(data: *mut sift_pg_sys::pg::IndexFetchTableData) [rel = fetch_rel(data.cast()).cast()] => crate::leaf::slot_fetch::ft_index_end_try(data.cast());
}

pub unsafe extern "C" fn sift_tbl_f2_index_fetch_begin_rs(
    rel: *mut sift_abi::HostRel,
) -> *mut sift_pg_sys::pg::IndexFetchTableData {
    // SAFETY: caller passes valid relation handle.
    unsafe {
        crate::common::tbl_pg_out(rel, ptr::null_mut(), |out| {
            crate::leaf::slot_fetch::ft_index_begin_try(&*rel, core::ptr::from_mut(out).cast())
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_fetch_filter_page(
    data: *mut sift_pg_sys::pg::IndexFetchTableData,
    snap: *mut sift_abi::HostSnap,
    vblock: u32,
    offmask: *mut u64,
) -> c_int {
    // SAFETY: caller passes valid fetch data, snapshot, and offmask.
    unsafe {
        crate::common::tbl_pg_val(fetch_rel(data.cast()).cast(), || {
            let f = (*data.cast::<crate::leaf::slot_fetch::F2FetchShell>()).state();
            crate::leaf::slot_fetch::ft_filter_page_try(f, &*snap, vblock, &mut *offmask.cast())
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_index_fetch_tuple(
    scan: *mut sift_pg_sys::pg::IndexFetchTableData,
    tid: *const CItemPointerData,
    snap: *mut sift_abi::HostSnap,
    slot: *mut sift_abi::HostSlot,
    call_again: *mut bool,
    all_dead: *mut bool,
) -> bool {
    // SAFETY: caller passes valid fetch scan, tid, snapshot, and slot.
    unsafe {
        let rel = fetch_rel(scan.cast()).cast::<sift_abi::HostRel>();
        crate::common::tbl_pg_val(rel, || {
            let packed = item_ptr_bound_pack(*tid);
            let fetch = (*scan.cast::<crate::leaf::slot_fetch::F2FetchShell>()).state();
            let found = crate::leaf::slot_fetch::fetch_one(fetch, packed, &*snap, &*slot)?;
            *call_again = false;
            crate::leaf::slot_fetch::ft_index_finish_try(
                &*rel,
                packed,
                &*snap,
                found,
                all_dead.cast::<core::mem::MaybeUninit<bool>>().as_mut(),
            )?;
            Ok(found)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_fetch_order(
    scan: *mut sift_pg_sys::pg::IndexFetchTableData,
    tid: *const CItemPointerData,
) -> u64 {
    // SAFETY: caller passes valid fetch scan and tid pointer.
    unsafe {
        crate::common::tbl_pg_out(fetch_rel(scan.cast()).cast(), 0u64, |out| {
            crate::leaf::slot_fetch::ft_fetch_order_try(scan.cast(), item_ptr_bound_pack(*tid), out)
        })
    }
}
