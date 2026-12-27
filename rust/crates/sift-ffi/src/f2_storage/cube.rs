use sift_pg_f2_storage::host::CubeHost;
pub(super) const CUBE_HOST: CubeHost = CubeHost {
    sift_scube_view: crate::f2::cube::api_io::sift_scube_view,
    sift_scube_widen: crate::f2::cube::api_io::sift_scube_widen,
    sift_scube_dset_append: crate::f2::cube::cube::ops::sift_scube_dset_append,
    sift_scope_key_cube_mask_stored:
        crate::f2::cube::route_api::object::sift_scope_key_cube_mask_stored,
    sift_scope_key_dayrange_cube_stored:
        crate::f2::cube::route_api::object::sift_scope_key_dayrange_cube_stored,
    sift_scope_l2_find: crate::f2::cube::route_api::object::sift_scope_l2_find,
    sift_scope_meta_close: crate::f2::cube::route_api::object::sift_scope_meta_close,
};
