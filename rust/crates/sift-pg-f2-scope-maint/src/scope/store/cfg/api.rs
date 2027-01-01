use crate::scope::store::cfg::maps::{
    sift_rs_f2b_cfg, sift_rs_f2b_cfg_attrs, sift_rs_f2b_cfg_options, sift_rs_f2b_cfg_validate_opt,
    sift_rs_f2b_maps_sort_put, sift_rs_f2b_predicate_col,
};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::handles::{SiftF2ScopeCfg, SiftScopeOptions};
pub(crate) unsafe fn sift_f2s_cfg(
    rel: &sift_abi::HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    ord: i32,
    sc: *mut c_void,
) {
    unsafe {
        crate::pg_try_fn(rel.as_ptr(), || {
            sift_rs_f2b_cfg(rel, &*core::ptr::from_ref(store).cast(), ord, &mut *sc.cast())
        })
    };
}
pub unsafe extern "C" fn sift_scope_validate_dims(value: *const c_char) {
    unsafe {
        crate::pg_try_fn(ptr::null_mut(), || {
            sift_rs_f2b_cfg_validate_opt(0, (!value.is_null()).then(|| core::ffi::CStr::from_ptr(value)))
        });
    }
}
pub unsafe extern "C" fn sift_scope_validate_ring_cols(value: *const c_char) {
    unsafe {
        crate::pg_try_fn(ptr::null_mut(), || {
            sift_rs_f2b_cfg_validate_opt(1, (!value.is_null()).then(|| core::ffi::CStr::from_ptr(value)))
        });
    }
}
pub unsafe extern "C" fn sift_scope_validate_measures(value: *const c_char) {
    unsafe {
        crate::pg_try_fn(ptr::null_mut(), || {
            sift_rs_f2b_cfg_validate_opt(2, (!value.is_null()).then(|| core::ffi::CStr::from_ptr(value)))
        });
    }
}
pub unsafe extern "C" fn sift_f2s_cfg_options(
    base: *mut sift_abi::HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    ord: i32,
    options: *const SiftScopeOptions,
    sc: *mut SiftF2ScopeCfg,
    missing_ok: bool,
) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_try_fn(base.cast(), || {
            sift_rs_f2b_cfg_options(
                base.cast(),
                &*store,
                ord,
                options.cast(),
                &mut *sc.cast::<crate::scope::store::cfg::structs::CScopeCfgFull>(),
                missing_ok,
                &mut ret_val,
            )
        });
    }
    ret_val
}
pub unsafe extern "C" fn sift_f2s_index_attrs(
    base: *mut sift_abi::HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    cfg: *const SiftF2ScopeCfg,
) -> *mut sift_abi::PgBitmapset {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_try_fn(base.cast(), || {
            sift_rs_f2b_cfg_attrs(base.cast(), &*store, &*cfg.cast(), false, false, &mut ret_val)
        });
    }
    ret_val.cast()
}
pub(crate) unsafe fn sift_f2s_predicate_col(
    rel: Option<&sift_abi::HostRel>,
    store: &sift_pg_table::types::CSiftF2Store,
    att: i16,
) -> i32 {
    let mut ret_val = 0i32;
    unsafe {
        crate::pg_try_fn(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), || {
            sift_rs_f2b_predicate_col(rel, &*core::ptr::from_ref(store).cast(), att, &mut ret_val)
        });
    }
    ret_val
}
pub(crate) unsafe extern "C" fn sift_f2s_maps_sort_put(
    arg: *mut c_void,
    m: *const crate::scope::store::map_cells::CSiftScopeMapMeasure,
    count: u64,
) {
    unsafe {
        crate::pg_try_fn(ptr::null_mut(), || sift_rs_f2b_maps_sort_put(arg, m, count));
    }
}
