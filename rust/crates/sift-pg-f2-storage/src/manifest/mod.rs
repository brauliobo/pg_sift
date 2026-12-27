//! Live C-ABI FFI for Format 2 FSM, Manifest, ColDelta, and KeyJournal (`f2::manifest`).

pub mod aux;
pub mod batch;
pub mod col_delta;
pub mod col_delta_batch;
pub mod col_delta_coalesce;
pub mod col_delta_diff;
pub mod col_delta_idx;
pub mod col_delta_overlay;
pub mod col_delta_types;
pub mod col_vac_sparse;
pub mod common;
pub mod core;
pub mod core_ext_vis;
pub mod core_f2;
pub mod core_f2_dsm_rt;
pub mod core_f2_wrap;
pub mod core_f2_wrap_f2i;
pub mod core_f2_wrap_f2r;
pub mod core_f2_wrap_mf;
pub mod core_io;
pub mod core_walk_meta;
pub mod fm;
pub mod fm_entry;
pub mod fsm;
pub mod fsm_quarantine;
pub mod journal_pack;
pub mod mf;
pub mod ops;
pub mod owners_batch;
pub mod pg_io;
pub mod prog_vm_rt;
pub mod rt;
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
        fsm::core as fsm_core, fsm::rt_sweep as fsm_rt_sweep, journal_pack as journal_pack_ffi,
        mf::rt_read as mf_rt_read,
    };
}

pub mod legacy_r3 {
    pub use super::fm;
}
