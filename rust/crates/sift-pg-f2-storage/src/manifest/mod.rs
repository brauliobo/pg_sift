//! Live C-ABI FFI for Format 2 FSM, Manifest, ColDelta, and KeyJournal (`f2::manifest`).

pub mod aux;
pub mod batch;
pub mod col_delta_batch;
pub mod col_delta_coalesce;
pub mod col_delta_core;
pub mod col_delta_diff;
pub mod col_delta_idx;
pub mod col_delta_overlay;
pub mod col_delta_types;
pub mod col_vac_sparse;
pub mod common;
pub mod core;
pub mod core_ext_vis;
pub mod core_f2_dsm_rt;
pub mod core_f2_leaf;
pub mod core_f2_wrap_f2i;
pub mod core_f2_wrap_f2r;
pub mod core_f2_wrap_mf;
pub mod core_f2_wrap_pg;
pub mod core_io_ops;
pub mod core_walk_meta;
pub mod fm_entry;
pub mod fm_leaf;
pub mod fsm_alloc;
pub mod fsm_check;
pub mod fsm_core;
pub mod fsm_entry;
pub mod fsm_ops;
pub mod fsm_ops_ext;
pub mod fsm_quarantine;
pub mod fsm_rehome_coalesce;
pub mod fsm_release_guard;
pub mod fsm_repack;
pub mod fsm_rt_chain;
pub mod fsm_rt_core;
pub mod fsm_rt_lists;
pub mod fsm_rt_r3;
pub mod fsm_rt_reclaim;
pub mod fsm_rt_release;
pub mod fsm_rt_slab;
pub mod fsm_rt_struct;
pub mod fsm_rt_sweep;
pub mod fsm_shrink;
pub mod fsm_slab_sweep;
pub mod journal_pack;
pub mod mf_io;
pub mod mf_rt_aux;
pub mod mf_rt_edit;
pub mod mf_rt_owners;
pub mod mf_rt_read;
pub mod mf_rt_tail;
pub mod mf_rt_write;
pub mod mf_state;
pub mod ops;
pub mod owners_batch;
pub mod pg_io;
pub mod prog_vm_rt;
pub mod rt_bulk;
pub mod rt_inspect;
pub mod rt_inspect_ops;
pub mod rt_io_meta;
pub mod rt_walk;
pub mod slab_reclaim_api;
pub mod tail_xlog;
pub mod tierdir;
pub mod vm_xlog_rt;
pub mod wide_cache_rt;

pub use common::*;

/// Transitional alias module preserving `crate::f2_fsm_manifest_ffi::*` paths.
#[allow(unused_imports)]
pub mod legacy_fsm {
    pub use super::common::*;
    pub use super::{
        aux as manifest_aux, batch as manifest_batch_ffi, col_delta_batch as col_delta_batch_ffi,
        col_delta_coalesce as col_delta_coalesce_ffi, col_delta_types, core as manifest_core,
        core_f2_dsm_rt, core_f2_leaf, core_f2_wrap_f2i, core_f2_wrap_f2r, core_f2_wrap_mf,
        core_f2_wrap_pg, core_io_ops, core_walk_meta as core_walk_meta_ffi,
        fsm_alloc as fsm_alloc_ffi, fsm_check, fsm_core, fsm_ops, fsm_ops_ext,
        fsm_repack as fsm_repack_ffi, fsm_rt_chain, fsm_rt_core, fsm_rt_lists, fsm_rt_r3,
        fsm_rt_reclaim, fsm_rt_release, fsm_rt_slab, fsm_rt_struct, fsm_rt_sweep,
        fsm_slab_sweep as fsm_slab_sweep_ffi, journal_pack as journal_pack_ffi, mf_io, mf_rt_aux,
        mf_rt_edit, mf_rt_owners, mf_rt_read, mf_rt_tail, mf_rt_write, mf_state,
        ops as manifest_ops, owners_batch as manifest_owners_batch_ffi, pg_io, prog_vm_rt,
        rt_bulk as f2_rt_bulk, rt_inspect as f2_rt_inspect, rt_inspect_ops as f2_rt_inspect_ops,
        rt_io_meta as f2_rt_io_meta, rt_walk as f2_rt_walk, slab_reclaim_api, vm_xlog_rt,
        wide_cache_rt,
    };
}

/// Transitional alias module preserving `crate::r3_f2_fm_ffi::*` paths.
#[allow(unused_imports)]
pub mod legacy_r3 {
    pub use super::common::*;
    pub use super::{
        col_delta_core, col_delta_diff, col_delta_idx, col_delta_overlay, col_vac_sparse,
        core_ext_vis, fm_entry as fm_entry_ffi, fm_leaf, fsm_entry as fsm_entry_ffi,
        fsm_quarantine, fsm_rehome_coalesce, fsm_release_guard, fsm_shrink,
        tail_xlog as manifest_tail_xlog, tierdir as manifest_tierdir,
    };
}
