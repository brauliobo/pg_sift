use super::*;
#[derive(Debug)]
pub struct CubeHost {
    pub sift_scope_l2_find: sift_pg_base::host_type!(
        c_unsafe,
        (*const SiftScopeMetaC, i64, *mut SiftScopeL2RootC),
        *const SiftScopeL2RootC
    ),
    pub sift_scope_meta_close: sift_pg_base::host_type!(c_unsafe, (*mut SiftScopeMetaC), ()),
}
