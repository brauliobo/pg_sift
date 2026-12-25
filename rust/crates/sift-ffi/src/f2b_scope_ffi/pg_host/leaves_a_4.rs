//! Thin Rust leaf wrappers backed by `sift_f2s_pg_query`, `sift_f2s_pg_op_a`,
//! `sift_f2s_phase_visit`, `pl_cte_leaf`, `c_host`, and Rust-owned statics.

#![allow(unused_imports)]
use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_abi::ffi::{CRelFileLocator, CSiftColDef, CSiftExtent, CSiftManifestScopeRef};
use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::c_host::{sift_host_stringinfo_append, sift_host_zstd_decompress};
use crate::f2a_cube_ffi::abi::{SiftScopeSectionC, StringInfoDataC};
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry};
use crate::planner_ir_ffi::pl_cte_leaf::{p_bms_add, p_list_len, p_list_nth, p_list_nth_int};

use super::super::cfg_structs::{CColDef, CF2Store, CScopeSpec};
#[cfg(feature = "testing")]
use super::super::chunk_tree_types::sift_f2_scope_chunk_stats;
use super::super::misc_utils::{CParBgPolicyEnv, sift_scope_xs, xs_on};
use super::super::scan_storage_ffi::CSiftScopeStorage;
use super::super::scope_caches::{CProbeEnv, CSiftScopeSpan};
use super::super::scope_structs::CScopeParts;
use super::super::store_structs::{CManifestRead, CSiftSecInput};
use super::super::w6_structs::{CScopeOptions, with_refreshes};
use super::{F2ScopeArgs, pg_a, pg_err_a, pg_q, pg_q_p, pg_q0, sift_f2s_phase_visit};

#[allow(unused_imports)]
use super::leaves_a::*;

pub(crate) unsafe fn sift_pg_scope_am_ref_header(
    st: *const CSiftScopeStorage,
    sref: *mut CSiftManifestScopeRef,
    hdr: *mut sift_f2_wire::caps::SiftDerivedLinkHeader,
    found_out: *mut bool,
    has_ref_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *has_ref_out = false;
        super::host_try_copy(
            || {
                *has_ref_out = super::super::am_rt::sift_scope_am_ref_header(
                    st.cast(),
                    sref.cast(),
                    hdr.cast(),
                    found_out,
                );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w4_scope_am_options_alias(
    rel: *mut c_void,
    out: *mut CScopeOptions,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_w4_scope_am_options(rel, out, err) }
}
