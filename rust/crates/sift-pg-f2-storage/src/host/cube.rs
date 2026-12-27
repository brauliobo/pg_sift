use super::*;
fn host() -> &'static CubeHost {
    &super::host().cube
}
sift_pg_base::host_table! {
CubeHost;
rs_unsafe fn sift_scube_view(
    a: *mut crate::f2::storage::cube::core::SiftScopeCubeAccC,
    shape: crate::f2::storage::cube::core::SiftScopeShapeC,
    leaf: *mut crate::f2::storage::cube::core::SiftScopeLeafAggC,
);
c_unsafe fn sift_scube_widen(
    a: *mut crate::f2::storage::cube::core::SiftScopeCubeAccC,
    to: *const crate::f2::storage::cube::core::SiftScopeShapeC,
);
rs_unsafe fn sift_scube_dset_append(
    a: *mut crate::f2::storage::cube::core::SiftScopeCubeAccC,
    d: u32,
    ids: *const i64,
    n: u32,
);
rs_unsafe fn sift_scope_key_cube_mask_stored(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    month: i32,
    need: crate::f2::storage::cube::core::SiftScopeNeedMaskC,
    out: *mut crate::f2::storage::cube::core::SiftScopeCubeAccC,
) -> bool;
rs_unsafe fn sift_scope_key_dayrange_cube_stored(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut crate::f2::storage::cube::core::SiftScopeCubeAccC,
) -> bool;
c_unsafe fn sift_scope_l2_find(
    m: *const SiftScopeMetaC,
    scope_key: i64,
    out: *mut SiftScopeL2RootC,
) -> *const SiftScopeL2RootC;
c_unsafe fn sift_scope_meta_close(m: *mut SiftScopeMetaC);
}
