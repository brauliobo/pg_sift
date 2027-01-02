//! Format 1 C-ABI vtable statics (`SiftColFormatOps`, `SiftColJournalOps`,
//! `SiftOrderOps`, `SiftHybridOps`, `SiftPreaggOps`, `SiftStoreParOps`,
//! `SiftScopeOps`) moved from `core_f1_pg.c` / `f1_pg_parallel_build.c` into
//! Rust so their callback implementations need not be `#[unsafe(no_mangle)]`.

use crate::host::scope_upper_paths;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::entry;

unsafe extern "C-unwind" {
    fn sift_worker_state_dir(fcinfo: *mut c_void) -> u64;
    fn sift_worker_history_dir(fcinfo: *mut c_void) -> u64;
}

extern "C-unwind" fn f1_sql(fn_id: c_int, fc: &sift_abi::HostCallInfo) -> u64 {
    match fn_id {
        0 => crate::maint::maintenance_exports::sift_col_f1_space(fc) as u64,
        1 => crate::maint::maintenance_exports::sift_col_f1_extents(fc) as u64,
        2 => crate::maint::maintenance_exports::sift_col_f1_shrink_history(fc) as u64,
        3 => crate::maint::maintenance_exports::sift_col_f1_index_info(fc) as u64,
        4 => crate::maint::maintenance_exports::sift_col_f1_segments(fc) as u64,
        5 => crate::maint::maintenance_exports::sift_col_f1_leaves(fc) as u64,
        6 => crate::root::acct::sift_col_f1_sections(fc),
        7 => crate::root::pg_verify::sift_col_f1_verify(fc),
        8 => crate::maint::maintenance_exports::sift_col_f1_maintain(fc) as u64,
        9 => crate::maint::maintenance_exports::sift_col_f1_maintenance_due(fc) as u64,
        10 => crate::maint::maintenance_exports::sift_col_f1_maintenance_status(fc) as u64,
        11 => crate::track::orphan_worker::sift_col_f1_tracking(fc) as u64,
        // SAFETY: `sift_worker_*_dir` expect the live `fcinfo` pointer passed by PostgreSQL.
        12 | 13 => unsafe {
            let p = ptr::from_ref(fc).cast_mut().cast();
            if fn_id == 12 { sift_worker_state_dir(p) } else { sift_worker_history_dir(p) }
        },
        14 => crate::leaf::rollup_callbacks::sift_col_f1_refresh(fc) as u64,
        15 => crate::root::cluster::sift_col_f1_clustering(fc),
        16 => crate::build::pg::choices_par::sift_rs_f1a2_col_index_choices(fc) as u64,
        _ => 0,
    }
}

extern "C" fn f1a2_scope_upper_paths(
    root: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
    input: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
    output: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
    extra: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
) {
    let raw = |p: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>| p.map_or(ptr::null_mut(), |r| r.as_ptr());
    // SAFETY: PostgreSQL gives the relations of the query that it plans, and the frame holds only plain values.
    unsafe {
        entry::run(ptr::null_mut(), || {
            let ops = (&raw const sift_f1_scope_ops).cast();
            Ok(sift_pg_base::pg::planning::planning(raw(root).cast(), |query| {
                scope_upper_paths(
                    &*ops,
                    query,
                    query.given(raw(input).cast()),
                    query.given(raw(output).cast()),
                    query.given(raw(extra).cast()),
                )
            })?)
        });
    }
}

#[repr(C)]
#[derive(Debug)]
pub struct F1ColJournalOpsC {
    pub accepts_auto_key: bool,
    pub fns: [*const c_void; 10],
}
unsafe impl Sync for F1ColJournalOpsC {}

#[unsafe(no_mangle)]
pub static sift_f1_journal_ops: F1ColJournalOpsC = F1ColJournalOpsC {
    accepts_auto_key: false,
    fns: [
        ptr::null(), // ready
        (crate::conn::pg::io::sift_conn_journal_on as *const u8).cast(),
        (crate::conn::pg::walk::sift_conn_take as *const u8).cast(),
        (crate::conn::pg::walk::sift_conn_vouches as *const u8).cast(),
        (crate::conn::pg::walk::sift_conn_inserted_rows as *const u8).cast(),
        (crate::conn::pg::walk::sift_conn_changed as *const u8).cast(),
        ptr::null(), // unchanged
        (crate::conn::pg::walk::sift_rs_f1_jops_state as *const u8).cast(),
        (crate::conn::pg::walk::sift_rs_f1_jops_alter as *const u8).cast(),
        (crate::conn::pg::walk::sift_rs_f1_jops_fill as *const u8).cast(),
    ],
};

#[repr(C)]
#[derive(Debug)]
pub struct F1OrderOpsC {
    pub sorted_by: *const c_void,
    pub lead_att: *const c_void,
    pub scan_rows: *const c_void,
    pub rows_end: *const c_void,
    pub rows_serves: u8,
    pub walk_rows: *const c_void,
    pub topn_open: *const c_void,
}
unsafe impl Sync for F1OrderOpsC {}

#[unsafe(no_mangle)]
pub static f1_order_ops: F1OrderOpsC = F1OrderOpsC {
    sorted_by: (crate::engine::pg::topn::sift_rs_f1_ord_sorted_by as *const u8).cast(),
    lead_att: (crate::engine::pg::topn::sift_rs_f1_ord_lead_att as *const u8).cast(),
    scan_rows: (crate::engine::pg::topn::sift_rs_f1_ord_scan_rows as *const u8).cast(),
    rows_end: (crate::engine::pg::topn::sift_rs_f1_ord_rows_end as *const u8).cast(),
    rows_serves: 0x0f, // SIFT_ROWS_ALL
    walk_rows: (crate::engine::pg::topn::sift_rs_f1_ord_walk_rows as *const u8).cast(),
    topn_open: (crate::engine::pg::topn::sift_rs_f1_ord_topn_open as *const u8).cast(),
};

#[repr(C)]
#[derive(Debug)]
pub struct F1HybridOpsC {
    pub numeric_keys: bool,
    pub facet_docvalues: bool,
    pub fns: [*const c_void; 10],
}
unsafe impl Sync for F1HybridOpsC {}

#[unsafe(no_mangle)]
pub static f1_hybrid_ops: F1HybridOpsC = F1HybridOpsC {
    numeric_keys: false,
    facet_docvalues: false,
    fns: [
        (crate::engine::pg::hyb_scope::sift_rs_f1_hyb_scan_entry as *const u8).cast(),
        (crate::engine::pg::hyb_scope::sift_rs_f1_hyb_survey_entry as *const u8).cast(),
        (crate::engine::pg::hyb_scope::sift_rs_f1_hyb_table_has_preds as *const u8).cast(),
        (crate::engine::pg::hyb_scope::sift_rs_f1_hyb_fold_begin_entry as *const u8).cast(),
        (crate::engine::misc_driver::sift_rs_f1_hyb_fold_cols as *const u8).cast(),
        (crate::engine::pg::hyb_scope::sift_rs_f1_hyb_fold_batch_entry as *const u8).cast(),
        (crate::engine::pg::hyb_scope::sift_rs_f1_hyb_fold_end_entry as *const u8).cast(),
        ptr::null(), // can_hybrid
        ptr::null(), // open_hybrid
        ptr::null(), // batch_scores
    ],
};

#[repr(C)]
#[derive(Debug)]
pub struct F1PreaggOpsC([*const c_void; 5]);
unsafe impl Sync for F1PreaggOpsC {}

#[unsafe(no_mangle)]
pub static f1_preagg_ops: F1PreaggOpsC = F1PreaggOpsC([
    (crate::engine::pg::cube::sift_rs_f1_pa_keeps_cubes as *const u8).cast(),
    (crate::engine::pg::cube::sift_rs_f1_pa_answered as *const u8).cast(),
    (crate::engine::pg::cube::sift_rs_f1_pa_stored_share as *const u8).cast(),
    ptr::null(), // stored_read_cost
    ptr::null(), // cohort_worth_stored
]);

#[repr(C)]
#[derive(Debug)]
pub struct F1ScopeOpsC([*const c_void; 27]);
unsafe impl Sync for F1ScopeOpsC {}

#[unsafe(no_mangle)]
pub static sift_f1_scope_ops: F1ScopeOpsC = F1ScopeOpsC([
    (crate::engine::pg::hyb_scope::sift_rs_f1_scp_readable as *const u8).cast(),
    ptr::null(), // readiness
    ptr::null(), // derived_readiness
    (crate::engine::pg::hyb_scope::sift_rs_f1_scp_count as *const u8).cast(),
    (crate::engine::pg::hyb_scope::f1_scope_layout as *const u8).cast(),
    ptr::null(), // derived_layout
    ptr::null(), // excl_ok
    ptr::null(), // ring_col
    (crate::engine::pg::hyb_scope::sift_rs_f1_scp_key_codes as *const u8).cast(),
    ptr::null(), // exec
    (crate::engine::pg::hyb_scope::sift_rs_f1_scp_key_members_entry as *const u8).cast(),
    (f1a2_scope_upper_paths as *const u8).cast(),
    ptr::null(), // topk_paths
    ptr::null(), // route_key
    ptr::null(), // route_member
    ptr::null(), // key_rows
    ptr::null(), // topk_window_in_reach
    ptr::null(), // members_covered
    ptr::null(), // key_summary_state
    ptr::null(), // route_share_est
    ptr::null(), // build_router
    ptr::null(), // build_member_router
    ptr::null(), // router_nparts
    ptr::null(), // router_counts
    ptr::null(), // router_equal
    ptr::null(), // router_intersect
    ptr::null(), // probe_members
]);

#[repr(C)]
#[derive(Debug)]
pub struct F1ColFormatOpsC {
    pub major: u16,
    pub name: *const c_char,
    pub first_build_phase: i64,
    pub max_leaves: *const c_void,
    pub infer_paths: bool,
    pub derived_leaves: *const c_void,
    pub init_rel: *const c_void,
    pub stored_layout: *const c_void,
    pub rekey_layout: *const c_void,
    pub take_leaves: *const c_void,
    pub alter_check: *const c_void,
    pub check_build_features: *const c_void,
    pub ambuild: *const c_void,
    pub ambuildempty: *const c_void,
    pub ambuildphasename: *const c_void,
    pub aminsert: *const c_void,
    pub ambulkdelete: *const c_void,
    pub amvacuumcleanup: *const c_void,
    pub amcostestimate: *const c_void,
    pub ambeginscan: *const c_void,
    pub amrescan: *const c_void,
    pub amgetbitmap: *const c_void,
    pub amgettuple: *const c_void,
    pub amendscan: *const c_void,
    pub amcanreturn: *const c_void,
    pub ammarkpos: *const c_void,
    pub amrestrpos: *const c_void,
    pub flush_held: *const c_void,
    pub track_trigger: *const c_void,
    pub track_reconcile: *const c_void,
    pub tracks_addresses: bool,
    pub deletes_heard: *const c_void,
    pub sql: *const c_void,
    pub journal: *const c_void,
    pub check: *const c_void,
}
unsafe impl Sync for F1ColFormatOpsC {}

#[unsafe(no_mangle)]
pub static sift_col_f1_ops: F1ColFormatOpsC = F1ColFormatOpsC {
    major: 1,
    name: c"f1".as_ptr(),
    first_build_phase: i64::MIN,
    max_leaves: (crate::root::rel::sift_f1_max_leaves as *const u8).cast(),
    infer_paths: false,
    derived_leaves: (crate::root::rel::sift_f1_derived_leaves as *const u8).cast(),
    init_rel: (crate::root::rel::sift_f1_init_rel as *const u8).cast(),
    stored_layout: (crate::root::rel::sift_f1_stored_layout as *const u8).cast(),
    rekey_layout: (crate::root::rel::sift_f1_rekey_layout as *const u8).cast(),
    take_leaves: ptr::null(),
    alter_check: (crate::root::rel::sift_f1_alter_check as *const u8).cast(),
    check_build_features: (crate::root::rel::sift_f1_check_build_features as *const u8).cast(),
    ambuild: (crate::build::pg::ops::sift_col_ambuild as *const u8).cast(),
    ambuildempty: (crate::build::pg::ops::sift_col_ambuildempty as *const u8).cast(),
    ambuildphasename: (crate::build::pg::ops::sift_col_ambuildphasename as *const u8).cast(),
    aminsert: (crate::root::am::sift_col_aminsert as *const u8).cast(),
    ambulkdelete: (crate::maint::maintenance_exports::sift_col_ambulkdelete as *const u8).cast(),
    amvacuumcleanup: (crate::maint::maintenance_exports::sift_col_amvacuumcleanup as *const u8).cast(),
    amcostestimate: (crate::amscan::pg_ord_hooks::sift_col_amcostestimate as *const u8).cast(),
    ambeginscan: (crate::amscan::pg_scan_itup::sift_col_ambeginscan as *const u8).cast(),
    amrescan: (crate::amscan::pg_scan_itup::sift_col_amrescan as *const u8).cast(),
    amgetbitmap: (crate::amscan::pg_scan_itup::sift_col_amgetbitmap as *const u8).cast(),
    amgettuple: (crate::amscan::pg_scan_itup::sift_col_amgettuple as *const u8).cast(),
    amendscan: (crate::amscan::pg_scan_itup::sift_col_amendscan as *const u8).cast(),
    amcanreturn: (crate::amscan::pg_scan_itup::sift_col_amcanreturn as *const u8).cast(),
    ammarkpos: (crate::amscan::pg_scan_itup::sift_col_ammarkpos as *const u8).cast(),
    amrestrpos: (crate::amscan::pg_scan_itup::sift_col_amrestrpos as *const u8).cast(),
    flush_held: (crate::root::am::sift_col_f1_flush_held as *const u8).cast(),
    track_trigger: (crate::track::rows::sift_col_f1_track_old_rows as *const u8).cast(),
    track_reconcile: (crate::track::orphan_worker::sift_col_f1_track_reconcile as *const u8).cast(),
    tracks_addresses: false,
    deletes_heard: ptr::null(),
    sql: (f1_sql as *const u8).cast(),
    journal: (&raw const sift_f1_journal_ops).cast(),
    check: (crate::root::pg_verify::sift_col_f1_check as *const u8).cast(),
};

unsafe extern "C" fn sift_f1_maint_vac_trunc(rel: *mut c_void) -> bool {
    // SAFETY: `rel` is an open index relation passed by the maintenance vtable.
    unsafe {
        (*sift_pg_col::am::relation_access::sift_col_options(rel.cast())
            .cast::<sift_pg_col::am::relation_access::SiftColOptionsC>())
        .vacuum_truncate
    }
}

unsafe extern "C" fn sift_f1_maint_dv_switched(rel: *mut c_void) {
    // SAFETY: `rel` is an open index relation holding the exclusive tombstone page lock.
    unsafe { sift_pg_sys::pg::UnlockPage(rel.cast(), 4, 7) };
}

const SIFT_WK_COL_MAINT: u32 = 2;

#[repr(C)]
#[derive(Debug)]
pub struct F1MaintOpsC {
    pub name: *const c_char,
    pub worker: u32,
    pub step_lock: c_int,
    pub vacuum_to_fixed_point: bool,
    pub vacuum_budget: bool,
    pub force_seals: bool,
    pub fns: [*const c_void; 22],
}
unsafe impl Sync for F1MaintOpsC {}

#[unsafe(no_mangle)]
pub static sift_maint_col_ops: F1MaintOpsC = F1MaintOpsC {
    name: c"sift_col".as_ptr(),
    worker: SIFT_WK_COL_MAINT,
    step_lock: 7, // ExclusiveLock
    vacuum_to_fixed_point: true,
    vacuum_budget: true,
    force_seals: true,
    fns: [
        (sift_pg_col::am::index_api::sift_col_is_index as *const u8).cast(),
        (crate::leaf::write_buffer_exports::sift_cwbuf_seal as *const u8).cast(),
        (crate::leaf::maintenance_callbacks::sift_rs_b2_mops_promote_next as *const u8).cast(),
        (crate::leaf::maintenance_callbacks::sift_rs_b2_mops_merge_next as *const u8).cast(),
        ptr::null(), // merge_locked
        (crate::leaf::maintenance_callbacks::sift_rs_b2_mops_bd_imm as *const u8).cast(),
        (crate::leaf::maintenance_callbacks::sift_rs_b2_mops_bd_wbuf as *const u8).cast(),
        (crate::root::tomblog::maint_bulkdelete_tomb as *const u8).cast(),
        (sift_f1_maint_vac_trunc as *const u8).cast(),
        (crate::leaf::write_buffer_exports::sift_cwbuf_rotate as *const u8).cast(),
        (crate::leaf::write_buffer_exports::sift_cwbuf_seal_vacuum as *const u8).cast(),
        ptr::null(), // vacuum_refresh
        (crate::leaf::maintenance_callbacks::sift_rs_b2_mops_net as *const u8).cast(),
        (crate::leaf::maintenance_callbacks::sift_rs_b2_mops_roots as *const u8).cast(),
        (crate::root::tomblog::maint_vacuum_log as *const u8).cast(),
        (crate::leaf::maintenance_callbacks::sift_rs_b2_mops_reap as *const u8).cast(),
        (crate::leaf::maintenance_callbacks::sift_rs_b2_mops_vac_done as *const u8).cast(),
        (crate::leaf::maintenance_callbacks::sift_rs_b2_mops_rewrite_due as *const u8).cast(),
        (crate::leaf::maintenance_callbacks::sift_rs_b2_mops_switching as *const u8).cast(),
        (sift_f1_maint_dv_switched as *const u8).cast(),
        (crate::leaf::maintenance_callbacks::sift_rs_b2_mops_relocated as *const u8).cast(),
        (crate::leaf::maintenance_callbacks::sift_rs_b2_mops_rewrite_all as *const u8).cast(),
    ],
};

#[repr(C)]
#[derive(Debug)]
pub struct F1TableFormatOpsC {
    pub format_major: u16,
    pub name: *const c_char,
    pub tam: *const c_void,
    pub stages_rows: bool,
    pub fns: [*const c_void; 16],
}
unsafe impl Sync for F1TableFormatOpsC {}

#[unsafe(no_mangle)]
pub static sift_tbl_f1_ops: F1TableFormatOpsC = F1TableFormatOpsC {
    format_major: 1,
    name: c"f1".as_ptr(),
    tam: (&raw const crate::dml::f1_tam::SIFT_TBL_F1_METHODS).cast(),
    stages_rows: true,
    fns: [
        ptr::null(), // slot_getattr_single
        ptr::null(), // option_check_set
        ptr::null(), // options_unapplied
        ptr::null(), // option_known
        (sift_pg_table::am::opts::sift_tbl_f1_option_names as *const u8).cast(),
        (sift_pg_table::am::opts_orch::sift_tbl_f1_option_default as *const u8).cast(),
        ptr::null(), // ddl_before
        ptr::null(), // ddl_after
        ptr::null(), // paths_changed
        (crate::dml::seg_layout::sift_tbl_f1_paths_check as *const u8).cast(),
        (crate::dml::scan::exec::sift_tbl_filter_page as *const u8).cast(),
        ptr::null(), // fetch_order
        (crate::dml::core_fetch::sift_tbl_nvblocks as *const u8).cast(),
        (crate::dml::modify::sift_tbl_f1_chain_end as *const u8).cast(),
        (crate::dml::aux_bulk::sift_tbl_f1_check as *const u8).cast(),
        ptr::null(), // dropping
    ],
};
