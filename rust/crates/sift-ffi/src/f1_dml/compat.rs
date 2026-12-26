//! Transitional module aliases preserving legacy `f1_tbl_dml_ffi` paths for active
//! sibling branches and integration tests.

#![allow(unused_imports)]

pub(crate) use crate::f1_dml::common::host_alloc_in;
#[cfg(feature = "host-pg")]
pub use crate::f1_dml::{
    am_slot as f1_am_slot, aux_bulk as f1_aux_bulk, aux_promote as f1_aux_promote,
    c_prims as f1_c_prims, core_dml as f1_core_dml, core_fetch as f1_core_fetch,
    core_gscan as f1_core_gscan_ffi, core_ops as f1_core_ops, core_orch as f1_core_orch,
    datum_io as f1_datum_io, fetch as f1_fetch_ffi, gcache as f1_gcache_ffi,
    gscan_exec as f1_gscan_exec, gscan_fetch as f1_gscan_fetch, leaf as f1_leaf,
    load_exec as f1_load_exec, load_ring as f1_load_ring, maint_orch as f1_maint_orch,
    promote_gscan as f1_promote_gscan_ffi, reader_exec as f1_reader_exec,
    reader_io as f1_reader_io, scan as f1_scan_ffi, scan_exec as f1_scan_exec,
    scan_idx as f1_scan_idx, scan_io as f1_scan_io, scan_orch as f1_scan_orch,
    seg_layout as f1_seg_layout, seg_maint as f1_seg_maint, stor_direct as f1_stor_direct,
    vac as f1_vac_ffi, vac_copy as f1_vac_copy, vac_exec as f1_vac_exec,
};
pub use crate::f1_dml::{
    col_delta as f2_col_delta, fold_group as f2_fold_group, lock_vm_vac as f2_lock_vm_vac,
    store_ks as f1_store_ks, table as f1_table, tomb_dv as f1_tomb_dv,
};
