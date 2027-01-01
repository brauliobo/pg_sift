use super::*;
#[derive(Debug)]
pub struct CubeHost {
    pub sift_scube_view: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut crate::f2::storage::cube::core::SiftScopeCubeAccC,
            crate::f2::storage::cube::core::SiftScopeShapeC,
            *mut crate::f2::storage::cube::core::SiftScopeLeafAggC
        ),
        ()
    ),
    pub sift_scube_widen: sift_pg_base::host_type!(
        c_unsafe,
        (
            *mut crate::f2::storage::cube::core::SiftScopeCubeAccC,
            *const crate::f2::storage::cube::core::SiftScopeShapeC
        ),
        ()
    ),
    pub sift_scube_dset_append: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut crate::f2::storage::cube::core::SiftScopeCubeAccC, u32, *const i64, u32),
        ()
    ),
    pub sift_scope_l2_find: sift_pg_base::host_type!(
        c_unsafe,
        (*const SiftScopeMetaC, i64, *mut SiftScopeL2RootC),
        *const SiftScopeL2RootC
    ),
    pub sift_scope_meta_close: sift_pg_base::host_type!(c_unsafe, (*mut SiftScopeMetaC), ()),
}
