//! Live C-ABI FFI cutover modules (`sift-col-api`, `sift-col-am`,
//! `sift-table-am`, `sift-table-f1`, `sift-table-f2`, `sift-f1-store`, `sift-f1-col`).

pub mod col_api;
pub mod f1_dict;
pub mod f1_dict_order;
pub mod f1_dict_parse;
pub mod f1_dict_ser;
pub mod f1_gorder;
pub mod f1_gorder_chunks;
pub mod f1_gorder_dec;
pub mod f1_gorder_meta;
pub mod f1_gorder_read;
pub mod f1_gorder_seek;
pub mod f1_gquant;
pub mod f1_ktab;
pub mod f1_live;
pub mod f1_point;
pub mod f1_runs;
pub mod f1_setsum;
pub mod f1_setsum_query;
pub mod host_helpers;

#[cfg(feature = "host-pg")]
pub mod table_cost_opts;
#[cfg(feature = "host-pg")]
pub mod table_row_pack;
#[cfg(feature = "host-pg")]
pub mod table_row_pack_read;
#[cfg(feature = "host-pg")]
pub mod table_row_state;

#[repr(C)]
union AtomicFnPtrCast<F: Copy> {
    raw: *mut core::ffi::c_void,
    typed: Option<F>,
}

/// Atomically loads a nullable C-ABI function pointer stored in an `AtomicPtr<c_void>`.
///
/// # Safety
/// Every non-null address stored in `slot` must be a valid function pointer of type `F`.
#[inline]
pub(crate) unsafe fn load_atomic_fn_ptr<F: Copy>(
    slot: &core::sync::atomic::AtomicPtr<core::ffi::c_void>,
) -> Option<F> {
    const {
        assert!(
            core::mem::size_of::<*mut core::ffi::c_void>() == core::mem::size_of::<Option<F>>()
        );
        assert!(
            core::mem::align_of::<*mut core::ffi::c_void>() == core::mem::align_of::<Option<F>>()
        );
    }
    let raw = slot.load(core::sync::atomic::Ordering::Acquire);
    // SAFETY: caller guarantees `slot` holds null or a valid `F`; Option<fn> has pointer layout.
    unsafe { AtomicFnPtrCast { raw }.typed }
}
