use crate::scope::store::cfg::maps::{
    sift_rs_f2b_cfg, sift_rs_f2b_cfg_attrs, sift_rs_f2b_cfg_options, sift_rs_f2b_cfg_validate_opt,
    sift_rs_f2b_predicate_col,
};
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull, CScopeOptions};
use core::ffi::c_char;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::{SiftF2ScopeCfg, SiftScopeOptions};

pub(crate) fn sift_f2s_cfg(rel: &HostRel, store: &CF2Store, ord: i32, sc: &mut CScopeCfgFull) {
    unsafe { crate::pg_try_fn(rel.as_ptr(), || sift_rs_f2b_cfg(rel, store, ord, sc)) };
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
pub(crate) fn sift_f2s_cfg_options_rs(
    base: Option<&HostRel>,
    store: &CF2Store,
    ord: i32,
    options: &CScopeOptions,
    sc: &mut CScopeCfgFull,
    missing_ok: bool,
) -> bool {
    unsafe { crate::pg_result_val(base, || sift_rs_f2b_cfg_options(base, store, ord, options, sc, missing_ok)) }
}
pub extern "C" fn sift_f2s_cfg_options(
    base: Option<&HostRel>,
    store: Option<&sift_pg_table::types::CSiftF2Store>,
    ord: i32,
    options: Option<&SiftScopeOptions>,
    sc: Option<&mut SiftF2ScopeCfg>,
    missing_ok: bool,
) -> bool {
    let (Some(store), Some(options), Some(sc)) = (store, options, sc) else {
        return false;
    };
    unsafe {
        sift_f2s_cfg_options_rs(
            base,
            &*core::ptr::from_ref(store).cast(),
            ord,
            &*core::ptr::from_ref(options).cast(),
            &mut *core::ptr::from_mut(sc).cast(),
            missing_ok,
        )
    }
}
pub(crate) fn sift_f2s_index_attrs_rs(
    base: Option<&HostRel>,
    store: &CF2Store,
    cfg: &CScopeCfgFull,
) -> *mut sift_abi::PgBitmapset {
    unsafe { crate::pg_result_val(base, || sift_rs_f2b_cfg_attrs(base, store, cfg, false, false)) }
}
pub extern "C" fn sift_f2s_index_attrs(
    base: Option<&HostRel>,
    store: Option<&sift_pg_table::types::CSiftF2Store>,
    cfg: Option<&SiftF2ScopeCfg>,
) -> *mut sift_abi::PgBitmapset {
    let (Some(store), Some(cfg)) = (store, cfg) else {
        return core::ptr::null_mut();
    };
    unsafe { sift_f2s_index_attrs_rs(base, &*core::ptr::from_ref(store).cast(), &*core::ptr::from_ref(cfg).cast()) }
}
pub(crate) fn sift_f2s_predicate_col(rel: Option<&HostRel>, store: &CF2Store, att: i16) -> i32 {
    unsafe { crate::pg_result_val(rel, || sift_rs_f2b_predicate_col(rel, store, att)) }
}
