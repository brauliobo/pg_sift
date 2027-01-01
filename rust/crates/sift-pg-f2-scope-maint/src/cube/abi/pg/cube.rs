use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub(crate) fn sift_pg_cube_palloc0(p_0: *mut sift_abi::handles::F2aProbeVtable, p_1: *mut c_void, p_2: *mut *mut sift_abi::handles::SiftScopePairMap, u_0: u64, n_0: u32, n_1: u32);
    pub(crate) fn sift_pg_cube_scope_meta_fit(p_0: *const sift_abi::handles::SiftScopeMeta, p_1: *mut sift_abi::handles::SiftScopeCubeAcc);
    pub(crate) fn sift_pg_cube_sift_f2_gate();
    pub(crate) fn sift_pg_cube_scope_par_merge_stitch_hook(p_0: *const sift_abi::handles::SiftEmitStreamStitch, n_1: u32);
    pub(crate) fn sift_pg_cube_buf_file_delete_file_set(p_0: *mut sift_abi::PgSharedFileSet, p_1: *const core::ffi::c_char);
    pub(crate) fn sift_pg_cube_api_check_desc(p_0: *mut sift_abi::HostCallInfo, p_1: *mut sift_abi::handles::SiftApiRel, p_2: *mut *mut sift_pg_sys::pg::ReturnSetInfo, p_3: *mut *mut sift_abi::HostRel, n_1: *mut u32, b_0: bool);
    pub(crate) fn sift_pg_cube_rel_must_exist(p_0: *mut sift_abi::handles::SiftApiRel, p_1: *mut sift_abi::handles::SiftDerivedBase, p_2: *mut *mut sift_abi::HostRel, p_3: *mut *mut sift_abi::HostRel, p_4: *mut sift_abi::ffi::CSiftManifestScopeRef, b_0: *mut bool);
    pub(crate) fn sift_pg_cube_col_meta_read(p_0: *mut sift_abi::handles::SiftApiRel, p_1: *mut *mut sift_abi::ffi::CSiftManifestScopeRef, n_1: *mut u32);
    pub(crate) fn sift_pg_cube_part_open(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::ffi::CSiftManifestScopeRef, p_2: *mut sift_abi::handles::SiftScopeMeta, u_0: *mut u64, u_1: *mut u64, u_2: *mut u64, b_0: *mut bool);
    pub(crate) fn sift_pg_cube_scope_specs(p_0: *mut sift_pg_sys::pg::ReturnSetInfo, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostRel, p_3: *mut sift_abi::ffi::CSiftManifestScopeRef, p_4: *mut sift_abi::handles::SiftScopeMeta, i_0: i64, u_0: u64, u_1: u64, u_2: u64, b_0: bool, b_1: bool);
    pub(crate) fn sift_pg_cube_horizon_vacuum_read_end(p_0: *mut sift_abi::handles::SiftApiRel, p_1: *mut sift_abi::handles::SiftDerivedBase, p_2: *mut sift_abi::HostRel, b_0: bool);
}
