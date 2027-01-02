use crate::f2::api_dml_scan::item_ptr_bound_pack;
use crate::leaf::slot_fetch::F2FetchShell;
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
                unsafe { crate::common::tbl_pg_void($rel.as_ref(), || $body) }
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
    sift_tbl_f2_index_fetch_reset(data: *mut sift_pg_sys::pg::IndexFetchTableData) [rel = (*data.cast::<F2FetchShell>()).rel] => crate::leaf::slot_fetch::ft_index_reset_try(&mut *data.cast());
    #[unsafe(no_mangle)]
    sift_tbl_f2_index_fetch_end(data: *mut sift_pg_sys::pg::IndexFetchTableData) [rel = (*data.cast::<F2FetchShell>()).rel] => { crate::leaf::slot_fetch::ft_index_end(data.cast::<F2FetchShell>().read()); Ok(()) };
}

pub extern "C" fn sift_tbl_f2_index_fetch_begin_rs(
    rel: Option<&sift_abi::HostRel>,
) -> *mut sift_pg_sys::pg::IndexFetchTableData {
    let Some(rel) = rel else { return ptr::null_mut() };
    crate::common::tbl_pg_val(Some(rel), || Ok(crate::leaf::slot_fetch::ft_index_begin_try(rel)?.as_ptr().cast()))
}
pub extern "C" fn sift_tbl_f2_fetch_filter_page(
    data: Option<&sift_pg_sys::pg::IndexFetchTableData>,
    snap: Option<&sift_abi::HostSnap>,
    vblock: u32,
    offmask: Option<&mut [u64; crate::common::SIFT_TBL_OFFMASK_WORDS]>,
) -> c_int {
    let (Some(data), Some(snap), Some(offmask)) = (data, snap, offmask) else { return 0 };
    // SAFETY: `data` is a valid `F2FetchShell` prefix; `snap` and `offmask` are valid.
    unsafe {
        let shell = core::ptr::from_ref(data).cast::<F2FetchShell>().cast_mut();
        crate::common::tbl_pg_val((*shell).rel.as_ref(), || {
            let f = (*shell).state();
            crate::leaf::slot_fetch::ft_filter_page_try(f, snap, vblock, offmask)
        })
    }
}
pub extern "C" fn sift_tbl_f2_index_fetch_tuple(
    scan: Option<&sift_pg_sys::pg::IndexFetchTableData>,
    tid: Option<&CItemPointerData>,
    snap: Option<&sift_abi::HostSnap>,
    slot: Option<&sift_abi::HostSlot>,
    call_again: Option<&mut bool>,
    all_dead: Option<&mut core::mem::MaybeUninit<bool>>,
) -> bool {
    let (Some(scan), Some(tid), Some(snap), Some(slot), Some(call_again)) = (scan, tid, snap, slot, call_again) else {
        return false;
    };
    // SAFETY: `scan` is a valid `F2FetchShell` prefix; `tid`, `snap`, `slot`, and output flags are valid.
    unsafe {
        let shell = core::ptr::from_ref(scan).cast::<F2FetchShell>().cast_mut();
        let rel = (*shell).rel;
        crate::common::tbl_pg_val(rel.as_ref(), || {
            let packed = item_ptr_bound_pack(*tid);
            let fetch = (*shell).state();
            let found = crate::leaf::slot_fetch::fetch_one(fetch, packed, snap, slot)?;
            *call_again = false;
            crate::leaf::slot_fetch::ft_index_finish_try(&*rel, packed, snap, found, all_dead)?;
            Ok(found)
        })
    }
}
pub extern "C" fn sift_tbl_f2_fetch_order(
    scan: Option<&sift_pg_sys::pg::IndexFetchTableData>,
    tid: Option<&CItemPointerData>,
) -> u64 {
    let (Some(scan), Some(tid)) = (scan, tid) else { return 0 };
    // SAFETY: `scan` is a valid `F2FetchShell` prefix and `tid` is valid.
    unsafe {
        let rel = (*core::ptr::from_ref(scan).cast::<F2FetchShell>()).rel;
        crate::common::tbl_pg_val(rel.as_ref(), || {
            crate::leaf::slot_fetch::ft_fetch_order_try(&*rel, item_ptr_bound_pack(*tid))
        })
    }
}
