//! Transitional module aliases preserving legacy `r3_f1_bm_ffi`, `r3_f1_ct_ffi`,
//! `r3_f1_ws_ffi`, `flip2_f1`, `f1_dml`, and `f1_tbl_dml_ffi` paths for untouched
//! sibling modules and integration tests.

#![allow(unused_imports)]

pub(crate) mod f1_dml {
    pub(crate) use crate::f1::dml::*;
}

pub mod f1_tbl_dml_ffi {
    pub(crate) use crate::f1::dml::common::host_alloc_in;
    #[cfg(feature = "host-pg")]
    pub use crate::f1::dml::{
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
    pub use crate::f1::dml::{store_ks as f1_store_ks, table as f1_table, tomb_dv as f1_tomb_dv};
    pub use crate::f2::col_delta_fold_group as f2_fold_group;
    pub use crate::f2::lock_vm_vac as f2_lock_vm_vac;
    pub use crate::table::col_delta_abi as f2_col_delta;
}

pub mod flip2_f1 {
    pub use crate::f1::core::*;
    pub use crate::f1::pagg::{
        build as pagg_build, opt as pagg_opt, opt_parse as pagg_opt_parse, read as pagg_read,
        reader_preagg, rollup_build as pagg_rollup_build, rollup_read as pagg_rollup_read,
        super_leaf as pagg_super, types as pagg_types,
    };
}

#[cfg(feature = "host-pg")]
pub(crate) mod r3_f1_bm_ffi {
    pub(crate) use crate::f1::abi::bm as abi;
    pub(crate) use crate::f1::abi::pg_req as pg_req_a;
    pub(crate) use crate::f1::build;
    pub(crate) use crate::f1::common::{
        align8, align8_u64, alloc_huge_in, check_host_st, corrupt_err, err_from_buf, invalid_err,
        regrow_huge_in, status_from_u32, zero_si,
    };
    pub(crate) use crate::f1::conn;
    pub(crate) mod f1_engine {
        pub(crate) use crate::f1::engine::preagg_eval as preagg_eval_ffi;
        pub(crate) use crate::f1::engine::*;
    }
    pub(crate) use crate::f1::keycols;
    pub(crate) use crate::f1::leaf::{b1_exports, leaf_b1, leaf_b1_seg, leaf_b1_sort, leaf_b2};
    pub(crate) use crate::f1::maint;
    pub(crate) use crate::f1::order;
    pub(crate) mod root {
        pub(crate) use crate::f1::root::rel_cache_api as rel_cache_ffi;
        pub(crate) use crate::f1::root::*;
    }
    pub(crate) use crate::f1::scope;
    pub(crate) use crate::f1::seg;
    pub(crate) use crate::f1::seg_write;
    pub(crate) use crate::f1::track;
}

#[cfg(feature = "host-pg")]
pub(crate) mod r3_f1_ct_ffi {
    pub(crate) use crate::f1::common::{
        corrupt_index_err, corrupt_other_err, err_from_buf, invalid_err, invariant_err, limit_err,
        pg_alloc_u8 as pg_alloc, pg_free,
    };
    pub(crate) use crate::f1::consts::{
        SIFT_BLCKSZ, SIFT_LANES, SIFT_MAX_EXTENTS, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD,
        SIFT_PAGE_SPECIAL_SIZE,
    };
    pub(crate) use crate::f1::dml::{
        maint_load as tbl_maint_load, mvcc as tbl_mvcc, scan_reader as tbl_scan_reader,
        wbuf as tbl_wbuf,
    };
    pub(crate) use crate::f1::ks::{
        rel as ks_rel, run as ks_run, run_write as ks_run_write, view as ks_view,
    };
    pub(crate) use crate::f1::lane::{
        lane as core_lane, live as core_f1_live, live_repair as core_live_repair,
        live2 as core_f1_live2, ops as core_f1_lane_ops, write as core_f1_lane_write,
    };
    pub(crate) use crate::f1::store::types::{
        CSiftChainRef, CSiftDirChain, CSiftDirInner, CSiftDirPart, CSiftExtent, CSiftFreeExtent,
        CSiftSegEntry,
    };
    pub(crate) use crate::f1::store::{
        dirchain as core_dirchain, dirchain_memo as core_dirchain_memo,
        dirchain_write as core_dirchain_write, eng as core_f1_eng, eng_tbl as core_f1_eng_tbl,
        fl_ops as core_f1_fl_ops, freelist as core_freelist, freelist_ops as core_freelist_ops,
        host as f1_host, inspect as core_inspect, inspect_maint as core_f1_inspect_maint,
        inspect_ops as core_f1_inspect_ops, relocate as core_relocate, shims as f1_shims,
        shims_ext as f1_shims_ext, shrink_layout as core_shrink_layout, space as core_space,
        space_ops as core_space_ops, space_ops_ext as core_f1_space_ops,
        space_steps as core_f1_space_steps, store as core_store, store_abi as core_f1_store_abi,
        store_abi2 as core_f1_store_abi2, store_entry as f1_store_entry_ffi,
        store_ops as core_f1_store_ops, store_upd as core_store_upd,
        store_upd_ops as core_f1_store_upd_ops,
    };
    pub(crate) use crate::f1::tomb::{
        abi as core_tomb_abi, entry as f1_tomb_entry_ffi, ext_abi as core_f1_tomb_ext_abi,
        iter as core_tomb_iter, journal as core_tomb_journal, ops as core_f1_tomb_ops,
        rewrite as core_f1_tomb_rewrite, runtime as core_tomb_runtime, shims as f1_shims_tomb,
        tomb as core_tomb, verdict as core_tomb_verdict, write as core_tomb_write,
    };
}

#[cfg(feature = "host-pg")]
pub(crate) mod r3_f1_ws_ffi {
    pub(crate) use crate::f1::abi::src as abi_src;
    pub(crate) use crate::f1::abi::ws as abi;
    pub(crate) use crate::f1::amscan;
    pub(crate) use crate::f1::common::{
        alloc_in_typed, alloc_zero_in_typed, allocset_create, corrupt_data_err, err_from_buf,
        invariant_err, palloc_typed, palloc0_typed, pg_alloc_aligned as pg_alloc, pg_free,
        pg_realloc, unsupported_err,
    };
    pub(crate) use crate::f1::leaf::{
        b3_exports, b3_exports_wbuf, b3_hooks_a, b3_hooks_a2, b3_hooks_a3, b3_scan, b3_scan_open,
        b3_scan_scope, b3_vtables, b3_wbuf, b3_wbuf_arena, leaf_b3,
    };
    pub(crate) use crate::f1::pagg::unit as pagg_unit;
    pub(crate) use crate::f1::reader;
    pub(crate) use crate::f1::reader::meta as reader_meta;
    pub(crate) use crate::f1::reader::unit as reader_unit;
    pub(crate) use crate::f1::scan;
    pub(crate) use crate::f1::store_ops;
    pub(crate) use crate::f1::store_ops::batch as store_ops_batch;
    pub(crate) use crate::f1::store_ops::elem as store_ops_elem;
    pub(crate) use crate::f1::store_ops::member as store_ops_member;
    pub(crate) use crate::f1::store_ops::par as store_ops_par;
    pub(crate) use crate::f1::store_ops::prune as store_prune;
    pub(crate) use crate::f1::store_ops::sel as src_sel;
    #[cfg(feature = "testing")]
    pub(crate) use crate::f1::store_ops::test_query;
    pub(crate) use crate::f1::store_ops::wide as src_wide;
    pub(crate) use crate::f1::store_ops::widescan;
    pub(crate) use crate::f1::store_ops::zone as store_ops_zone;
    pub(crate) use crate::f1::wbuf;
}
