use sift_pg_f2_storage::host::CubeHost;
pub(super) const CUBE_HOST: CubeHost = CubeHost {
    sift_scope_l2_find: crate::f2::cube::route_api::object::sift_scope_l2_find,
    sift_scope_meta_close: crate::f2::cube::route_api::object::sift_scope_meta_close,
};
