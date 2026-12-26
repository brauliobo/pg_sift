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
pub mod fsm_page_ops;
pub mod fsm_quarantine;
pub mod fsm_rehome_coalesce;
pub mod fsm_release_guard;
pub mod fsm_repack;
pub mod fsm_rt_chain;
pub mod fsm_rt_core;
pub mod fsm_rt_lists;
pub mod fsm_rt_reclaim;
pub mod fsm_rt_release;
pub mod fsm_rt_slab;
pub mod fsm_rt_struct;
pub mod fsm_rt_sweep;
pub mod fsm_shrink;
pub mod fsm_slab_sweep;
pub mod fsm_tree;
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

pub mod legacy_fsm {
    pub use super::common::{CSiftExtent, CSiftFsmSlabTableHdr, CSiftTailCoarse};
    pub use super::{
        aux as manifest_aux, col_delta_batch as col_delta_batch_ffi, core as manifest_core,
        fsm_core, fsm_rt_sweep, journal_pack as journal_pack_ffi, mf_rt_read,
    };
}

pub mod legacy_r3 {
    pub use super::fm_leaf;
}
