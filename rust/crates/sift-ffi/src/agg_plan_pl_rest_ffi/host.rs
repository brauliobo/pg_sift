//! `SIFT_HOST_TRY`-safe FFI wrappers around `src/host_pg/agg_plan_pg_pl_rest.c`
//! and external C planner function pointers (never invoked directly from Rust!).

#![cfg(feature = "host-pg")]

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::host_try;

use super::abi::{CSiftAggCostIn, CSiftAggKey, CSiftAggRel, CSiftAggResolver};
use crate::agg_exec_f2_ffi::expr_str::{CSiftAggCol, CSiftAggDerive};
pub(crate) use crate::f2e_f2agg_ffi::map_kmap_ffi::sift_agg_pgexpr_item;
use crate::r3_aex_ffi::agg_abi::{CSiftAggCall, CSiftAggExt, CSiftAggSpec};

unsafe extern "C" {
    pub fn sift_pl_node_get(op: u32, a: u64, b: u64, out: *mut u64);
    pub fn sift_pl_node_set(op: u32, a: u64, b: u64, c: u64, d: u64);
    pub fn sift_pl_pg_try(
        op: u32,
        a: *const u64,
        na: c_int,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_pl_try_fn(
        sig: u32,
        fn_ptr: *mut c_void,
        a: *const u64,
        na: c_int,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // External C planner functions — NEVER called directly from Rust; ONLY passed
    // as function pointers into `sift_pl_try_fn` (which runs inside `SIFT_HOST_TRY`)!
    pub fn agg_cte_body_expr_may_raise_stack(
        parents: *const c_void,
        body: *mut c_void,
        n: *mut c_void,
        quiet_ctes: *const c_void,
        use_quals: bool,
    ) -> bool;
    pub fn agg_index_complete(ii: *const c_void) -> bool;
    pub fn agg_inner_quals(n: *mut c_void) -> *mut c_void;
    pub fn agg_node_has_extern_param(node: *const c_void) -> bool;
    pub fn agg_node_has_param(node: *const c_void) -> bool;
    pub fn agg_node_may_raise(n: *mut c_void) -> bool;
    pub fn agg_node_nonstrict(n: *mut c_void) -> bool;
    pub fn agg_node_null_on_null(n: *mut c_void) -> bool;
    pub fn agg_op_strategy(opno: u32, typ: u32) -> c_int;
    pub fn agg_planned_expr_may_raise(root: *mut c_void, n: *mut c_void) -> bool;
    pub fn agg_planned_qual_may_raise(root: *mut c_void, n: *mut c_void) -> bool;
    pub fn agg_planned_virtual_expr_may_raise(root: *mut c_void, n: *mut c_void) -> bool;
    pub fn agg_query_aggs_may_raise(q: *mut c_void) -> bool;
    pub fn agg_query_expr_may_raise(q: *mut c_void, n: *mut c_void) -> bool;
    pub fn agg_query_has_rls(root: *mut c_void) -> bool;
    pub fn agg_query_qual_may_raise(q: *mut c_void, n: *mut c_void) -> bool;
    pub fn agg_query_reads_rls(q: *const c_void) -> bool;
    pub fn agg_query_rte_has_rls(q: *const c_void, rte: *const c_void) -> bool;
    pub fn agg_query_sorts_raise(q: *const c_void) -> bool;
    pub fn agg_rel_security_ok(root: *mut c_void, rel: *mut c_void) -> bool;
    pub fn agg_relid_has_rls(relid: u32) -> bool;
    pub fn agg_rte_has_rls(root: *mut c_void, rte: *const c_void) -> bool;
    pub fn agg_rte_raises_itself(rte: *const c_void) -> bool;
    pub fn agg_type_equal_image(typid: u32, coll: u32) -> bool;
    pub fn initplan_ok(root: *mut c_void, prm: *mut c_void) -> bool;
    pub fn sift_agg_agg_kind(a: *const c_void, kind: *mut u32) -> bool;
    pub fn sift_agg_agg_kind_with_constant(a: *const c_void, g: *mut CSiftAggCall) -> bool;
    pub fn sift_agg_aggs_row_cost(root: *mut c_void, spec: *const CSiftAggSpec) -> f64;
    pub fn sift_agg_arm_plan_note(arm: *const c_char, p: *const c_void, scan: f64, join_rows: f64);
    pub fn sift_agg_arm_priced_spill(
        arm: *const c_char,
        rows: f64,
        scan: f64,
        normal: f64,
        spill: f64,
        detail: *const c_char,
    );
    pub fn sift_agg_arm_refused_by(arm: *const c_char, why: u32, detail: *const c_char);
    pub fn sift_agg_arm_refused_rows(
        arm: *const c_char,
        why: u32,
        detail: *const c_char,
        rows: f64,
    );
    pub fn sift_agg_arm_used(level: c_int, arm: *const c_char);
    pub fn sift_agg_arms_noted() -> bool;
    pub fn sift_agg_att_not_null(relid: u32, att: c_int) -> bool;
    pub fn sift_agg_base_rel_ok(root: *mut c_void, rel: *mut c_void) -> bool;
    pub fn sift_agg_clause_prune(root: *mut c_void, clauses: *const c_void, lead_att: i16) -> f64;
    pub fn sift_agg_col_order_ok(typid: u32, collid: u32, total_order: bool) -> bool;
    pub fn sift_agg_cold_share(pages: f64) -> f64;
    pub fn sift_agg_compile_restore(p: *mut c_void, s: *const c_void);
    pub fn sift_agg_compile_text(p: *mut c_void) -> bool;
    pub fn sift_agg_const_grouping_ok(p: *const c_void, gf: *const c_void) -> bool;
    pub fn sift_agg_const_key_groupings(p: *mut c_void, out: *mut *mut c_void) -> bool;
    pub fn sift_agg_const_keys_as_written(p: *const c_void) -> bool;
    pub fn sift_agg_const_keys_number(p: *mut c_void, nexprs: c_int) -> c_int;
    pub fn sift_agg_const_keys_output(
        root: *mut c_void,
        tlist: *mut c_void,
        scan_tlist: *mut c_void,
        qual: *mut *mut c_void,
    ) -> *mut c_void;
    pub fn sift_agg_contains_quals(rel: *const CSiftAggRel, clause: *const c_void) -> *mut c_void;
    pub fn sift_agg_cut_find(cuts: *mut c_void, a: *mut c_void) -> *mut c_void;
    pub fn sift_agg_date_trunc_source(expr: *const c_void, stride_us: *mut i64) -> *const c_void;
    pub fn sift_agg_date_trunc_unit(node: *const c_void, stride_us: *mut i64) -> bool;
    pub fn sift_agg_deparse_planning(
        root: *mut c_void,
        e: *mut c_void,
        prefix: bool,
    ) -> *mut c_char;
    pub fn sift_agg_dim_keys_filter(
        root: *mut c_void,
        fact_oid: u32,
        x: *const CSiftAggExt,
        custom_plans: *mut c_void,
    );
    pub fn sift_agg_dim_keys_plan(root: *mut c_void, dim_paths: *const c_void);
    pub fn sift_agg_distinct_paths(
        root: *mut c_void,
        input_rel: *mut c_void,
        output_rel: *mut c_void,
    );
    pub fn sift_agg_distinct_sort_cost(root: *mut c_void, group_rows: f64) -> f64;
    pub fn sift_agg_doc_nulls_as_presence(p: *const c_void, e: *mut c_void) -> *mut c_void;
    pub fn sift_agg_exists_adopt_inits(root: *mut c_void, ext: *mut CSiftAggExt);
    pub fn sift_agg_ext_resolve(x: *mut CSiftAggExt, custom_plans: *const c_void);
    pub fn sift_agg_fact_numeric_paths(p: *mut c_void) -> *mut c_void;
    pub fn sift_agg_fetch_cost(is_table: bool) -> f64;
    pub fn sift_agg_filter_fold(a: *mut c_void) -> *mut c_void;
    pub fn sift_agg_force_price(p: *mut c_void);
    pub fn sift_agg_fuse_plan_ok(
        root: *mut c_void,
        spec: *const CSiftAggSpec,
        date_range_raises: *mut bool,
    ) -> bool;
    pub fn sift_agg_fuse_plan_paths(spec: *mut CSiftAggSpec);
    pub fn sift_agg_gen_compile(
        p: *mut c_void,
        a: *mut c_void,
        out: *mut CSiftAggCall,
    ) -> *mut c_void;
    pub fn sift_agg_gen_fits(spec: *const CSiftAggSpec, groups: f64) -> bool;
    pub fn sift_agg_gen_raises(aggs: *const c_void) -> bool;
    pub fn sift_agg_group_exprs_of(root: *mut c_void) -> *mut c_void;
    pub fn sift_agg_group_key_resno(root: *const c_void, idx: c_int) -> c_int;
    pub fn sift_agg_group_spill_cost(
        spec: *const CSiftAggSpec,
        groups: f64,
        rows: f64,
        need_bytes: *mut f64,
    ) -> f64;
    pub fn sift_agg_grouped_topk(sub: *mut c_void, k: i32, unique: bool) -> *mut c_void;
    pub fn sift_agg_has_numeric_paths(spec: *const CSiftAggSpec) -> bool;
    pub fn sift_agg_in_target(rel: *const c_void, v: *const c_void) -> bool;
    pub fn sift_agg_join_cut_rels(root: *mut c_void, out: *mut c_void) -> *mut c_void;
    pub fn sift_agg_join_has_custom_path(p: *const c_void) -> bool;
    pub fn sift_agg_join_parallel_safe(
        root: *mut c_void,
        rel: *const c_void,
        output_rel: *const c_void,
        spec: *const CSiftAggSpec,
        having: *mut c_void,
        child_paths: *mut c_void,
    ) -> bool;
    pub fn sift_agg_join_push_paths(
        root: *mut c_void,
        input_rel: *mut c_void,
        output_rel: *mut c_void,
        extra: *mut c_void,
    );
    pub fn sift_agg_join_rows_paths(
        root: *mut c_void,
        input_rel: *mut c_void,
        output_rel: *mut c_void,
        k: u32,
        cut: *mut c_void,
    );
    pub fn sift_agg_json_cast_order_ok(p: *mut c_void) -> bool;
    pub fn sift_agg_json_doc_att(
        rel: *const CSiftAggRel,
        e: *const c_void,
        att: *mut c_int,
    ) -> bool;
    pub fn sift_agg_json_group(
        rel: *const CSiftAggRel,
        e: *const c_void,
        out: *mut CSiftAggCol,
    ) -> bool;
    pub fn sift_agg_json_length_qual(rel: *const CSiftAggRel, clause: *const c_void)
    -> *mut c_void;
    pub fn sift_agg_json_presence(rel: *const CSiftAggRel, clause: *const c_void) -> c_int;
    pub fn sift_agg_json_qual(rel: *const CSiftAggRel, clause: *const c_void) -> *mut c_void;
    pub fn sift_agg_json_text_qual(rel: *const CSiftAggRel, op: *const c_void) -> *mut c_void;
    pub fn sift_agg_json_type_clash(s: *const CSiftAggSpec) -> bool;
    pub fn sift_agg_key_generic(s: *const CSiftAggSpec, c: *const CSiftAggCol) -> bool;
    pub fn sift_agg_kind_takes(kind: u32, typid: u32) -> bool;
    pub fn sift_agg_kind_takes_col(a: *const CSiftAggCall, check_path_avg: bool) -> bool;
    pub fn sift_agg_lateral_adopt(
        root: *mut c_void,
        dim_paths: *const c_void,
        dim_plans: *const c_void,
    );
    pub fn sift_agg_lateral_raising_ok(q: *mut c_void, rti: u32, raising: *mut c_void) -> bool;
    pub fn sift_agg_lookup_paths(
        root: *mut c_void,
        input_rel: *mut c_void,
        output_rel: *mut c_void,
        extra: *mut c_void,
        group_exprs: *mut c_void,
    );
    pub fn sift_agg_make_date_pli(base: *mut c_void, shift: *mut c_void) -> *mut c_void;
    pub fn sift_agg_marker_joins(p: *mut c_void);
    pub fn sift_agg_marker_take(p: *mut c_void, ri: *const c_void) -> bool;
    pub fn sift_agg_normal_cost(rel: *const c_void, k: f64) -> f64;
    pub fn sift_agg_note_normal(rel: *const c_void);
    pub fn sift_agg_numeric_paths(spec: *const CSiftAggSpec) -> *mut c_void;
    pub fn sift_agg_open_cost(
        root: *mut c_void,
        rel: *const c_void,
        spec: *const CSiftAggSpec,
        relid: u32,
        is_table: bool,
    ) -> f64;
    pub fn sift_agg_par_add_path(
        root: *mut c_void,
        rel: *mut c_void,
        output_rel: *mut c_void,
        serial_spec: *const CSiftAggSpec,
        scan: *const c_void,
        methods: *const c_void,
        scan_tlist: *mut c_void,
        having: *mut c_void,
        groups: f64,
        serial_total: f64,
        once_total: f64,
        child_paths: *mut c_void,
        passes: f64,
        as_written: bool,
    ) -> *const c_char;
    pub fn sift_agg_par_add_rows(
        root: *mut c_void,
        rel: *mut c_void,
        spec: *const CSiftAggSpec,
        scan_price: *const c_void,
        path: *const c_void,
        scan_tlist: *mut c_void,
        scan: f64,
        once: f64,
    ) -> *const c_char;
    pub fn sift_agg_par_rows_serial_why(
        root: *mut c_void,
        rel: *mut c_void,
        joins: bool,
    ) -> *const c_char;
    pub fn sift_agg_part_prune_at_start(spec: *const CSiftAggSpec) -> bool;
    pub fn sift_agg_part_prune_plan(
        root: *mut c_void,
        parent: *mut c_void,
        leaves: *mut c_void,
        spec: *mut CSiftAggSpec,
    );
    pub fn sift_agg_partition_rows_cost(p: *const c_void, total: *mut f64) -> f64;
    pub fn sift_agg_pg_derived_col(
        p: *mut c_void,
        e: *mut c_void,
        key: bool,
        col: *mut CSiftAggCol,
    ) -> bool;
    pub fn sift_agg_derived_col(
        p: *mut c_void,
        e: *mut c_void,
        key: bool,
        col: *mut CSiftAggCol,
    ) -> bool;
    pub fn sift_agg_pgexpr_vars(
        e: *const c_void,
        relid: u32,
        elem_relid: u32,
        vars: *mut *mut c_void,
    ) -> bool;
    pub fn sift_agg_placeholder_is_expr(root: *mut c_void, phv: *mut c_void) -> bool;
    pub fn sift_agg_plan_bind(p: *mut c_void, s: *const c_void, rel: *mut c_void) -> bool;
    pub fn sift_agg_plan_bound_scan(p: *mut c_void) -> *const c_void;
    pub fn sift_agg_plan_column(
        p: *mut c_void,
        e: *const c_void,
        numeric_ok: bool,
        out: *mut CSiftAggCol,
    ) -> bool;
    pub fn sift_agg_plan_expr_column(
        p: *mut c_void,
        e: *const c_void,
        out: *mut CSiftAggCol,
    ) -> bool;
    pub fn sift_agg_plan_fact_ok(root: *mut c_void, rel: *mut c_void) -> bool;
    pub fn sift_agg_plan_index(p: *mut c_void, irel: *mut c_void);
    pub fn sift_agg_plan_json_test(
        p: *mut c_void,
        test: *const c_void,
        values: bool,
    ) -> *mut c_void;
    pub fn sift_agg_plan_json_vars(p: *mut c_void, e: *const c_void, values: bool) -> *mut c_void;
    pub fn sift_agg_plan_opfamily(p: *const c_void, att: c_int) -> u32;
    pub fn sift_agg_plan_rows_notnull(p: *const c_void) -> *mut c_void;
    pub fn sift_agg_plan_scan_cost(p: *mut c_void, groups: f64, startup: *mut f64, total: *mut f64);
    pub fn sift_agg_plan_shape(
        root: *mut c_void,
        input_rel: *mut c_void,
        output_rel: *mut c_void,
    ) -> bool;
    pub fn sift_agg_plan_table(p: *mut c_void, relid: u32) -> bool;
    pub fn sift_agg_plan_unnest_keys(p: *const c_void) -> bool;
    pub fn sift_agg_preagg_has_elem_distinct(rel: *mut c_void) -> bool;
    pub fn sift_agg_price_preagg(
        root: *mut c_void,
        rel: *mut c_void,
        base: u32,
        spec: *mut CSiftAggSpec,
        scan: *const c_void,
        groups: f64,
        input_rows: f64,
        path: *mut c_void,
        scale_out: *mut f64,
    ) -> f64;
    pub fn sift_agg_qual_like_exact(pattern: *const c_void) -> bool;
    pub fn sift_agg_qual_private_strategy(opno: u32, opfamily: u32) -> c_int;
    pub fn sift_agg_quals_in_order(root: *mut c_void, infos: *mut c_void) -> *mut c_void;
    pub fn sift_agg_quals_sel(root: *mut c_void, quals: *mut c_void, var_relid: c_int) -> f64;
    pub fn sift_agg_read_numeric_path(
        p: *mut c_void,
        e: *const c_void,
        out: *mut CSiftAggCol,
    ) -> bool;
    pub fn sift_agg_read_of(
        p: *mut c_void,
        e: *const c_void,
        numeric_ok: bool,
        out: *mut CSiftAggCol,
    ) -> bool;
    pub fn sift_agg_reads_other_score(root: *mut c_void, relid: u32) -> bool;
    pub fn sift_agg_refuse(
        arm: *const c_char,
        why: u32,
        detail: *const c_char,
        scan: f64,
        normal: f64,
    );
    pub fn sift_agg_rel_exact_bounded(
        relid: u32,
        fact_varno: u32,
        arm_q: *const c_void,
        arm_quals: *const c_void,
        top: *const c_void,
    ) -> bool;
    pub fn sift_agg_rel_leaves(rel: *const CSiftAggRel) -> *const c_void;
    pub fn sift_agg_rel_owned(relid: u32, is_table: bool) -> bool;
    pub fn sift_agg_rel_row_frac(relid: u32) -> f64;
    pub fn sift_agg_rel_scannable(relid: u32) -> bool;
    pub fn sift_agg_rel_sorted_by(relid: u32, is_table: bool, atts: *const c_int, n: c_int)
    -> bool;
    pub fn sift_agg_rel_sources_alloc(
        root: *mut c_void,
        rel: *mut c_void,
        n: *mut c_int,
    ) -> *mut c_void;
    pub fn sift_agg_rels_have_index(root: *mut c_void, relids: *mut c_void) -> bool;
    pub fn sift_agg_reported_groups(p: *const c_void, group_exprs: *mut c_void, groups: f64)
    -> f64;
    pub fn sift_agg_scan_cost(in_p: *const CSiftAggCostIn, startup: *mut f64, total: *mut f64);
    pub fn sift_agg_scan_price(
        root: *mut c_void,
        rel: *mut c_void,
        ix: *const c_void,
        key: i16,
        vqual: *const c_void,
        open: *mut f64,
        total: *mut f64,
    );
    pub fn sift_agg_scope_detach_summary_paths(
        out: *mut c_void,
        prev_skip_out: *mut *const c_void,
    ) -> *mut c_void;
    pub fn sift_agg_scope_out_has_summary_path(out: *const c_void) -> bool;
    pub fn sift_agg_scope_reattach_summary_paths(
        root: *mut c_void,
        out: *mut c_void,
        detached: *mut c_void,
        prev_skip_out: *const c_void,
    );
    pub fn sift_agg_scope_restore_skip_preagg(prev_skip_out: *const c_void);
    pub fn sift_agg_scope_route_attach(p: *mut c_void);
    pub fn sift_agg_score_col(p: *mut c_void, e: *const c_void, out: *mut CSiftAggCol) -> bool;
    pub fn sift_agg_search_key_first(root: *mut c_void, rel: *mut c_void, postings: f64) -> bool;
    pub fn sift_agg_sets_groups(
        p: *const c_void,
        group_exprs: *mut c_void,
        rows: f64,
        use_card: bool,
    ) -> f64;
    pub fn sift_agg_single_refused(p: *mut c_void);
    pub fn sift_agg_slice_cuts(exprs: *mut c_void, having: *mut c_void) -> *mut c_void;
    pub fn sift_agg_source_group_path(
        root: *mut c_void,
        input_rel: *mut c_void,
        output_rel: *mut c_void,
        s: *const c_void,
        extra: *mut c_void,
        group_exprs: *mut c_void,
    );
    pub fn sift_agg_source_scan_price(
        root: *mut c_void,
        rel: *mut c_void,
        s: *const c_void,
        key: i16,
        open: *mut f64,
        total: *mut f64,
    );
    pub fn sift_agg_spec_ext(p: *mut c_void) -> *mut CSiftAggExt;
    pub fn sift_agg_spec_ncols_read(spec: *const CSiftAggSpec) -> c_int;
    pub fn sift_agg_spec_pack(s: *const CSiftAggSpec) -> *mut c_void;
    pub fn sift_agg_spec_path_avgs(spec: *const CSiftAggSpec) -> c_int;
    pub fn sift_agg_spec_renames(spec: *const CSiftAggSpec) -> bool;
    pub fn sift_agg_spec_unpack(l: *const c_void, params: *mut c_void) -> *mut CSiftAggSpec;
    pub fn sift_agg_star_column(p: *mut c_void, e: *const c_void, out: *mut CSiftAggCol) -> bool;
    pub fn sift_agg_star_pass_cost(
        x: *const CSiftAggExt,
        children: *mut c_void,
        scan: f64,
        passes: *mut f64,
    ) -> f64;
    pub fn sift_agg_star_rows_paths(
        root: *mut c_void,
        input_rel: *mut c_void,
        output_rel: *mut c_void,
        k: u32,
        cut: *mut c_void,
    );
    pub fn sift_agg_strip_safe_json_casts(p: *mut c_void, node: *mut c_void) -> *mut c_void;
    pub fn sift_agg_strip_zero_interval(e: *const c_void) -> *const c_void;
    pub fn sift_agg_table_qual_cost(root: *mut c_void, relid: u32, vqual: *const c_void) -> f64;
    pub fn sift_agg_tests_contains_quals(
        p: *mut c_void,
        clause: *const c_void,
        rest: *mut *mut c_void,
    ) -> *mut c_void;
    pub fn sift_agg_text_clause(rel: *mut c_void, ri: *mut c_void) -> bool;
    pub fn sift_agg_text_match(
        rel: *mut c_void,
        ri: *mut c_void,
        branches: *mut *mut c_void,
    ) -> *mut c_void;
    pub fn sift_agg_text_qual(p: *mut c_void, ri: *mut c_void) -> bool;
    pub fn sift_agg_threads_price(
        root: *mut c_void,
        rel: *mut c_void,
        spec: *const CSiftAggSpec,
        scan: *const c_void,
        groups: f64,
        once: f64,
        path: *mut c_void,
    );
    pub fn sift_agg_tid_qual(p: *mut c_void, ri: *const c_void) -> bool;
    pub fn sift_agg_topk_limit(sub: *mut c_void, unique: *mut bool) -> i32;
    pub fn sift_agg_topk_offset_cost(n: f64, k: f64, page: f64) -> f64;
    pub fn sift_agg_topn_bound(limit: *const c_void, offset: *const c_void) -> i64;
    pub fn sift_agg_topn_desc(root: *mut c_void, nkeys: c_int) -> *mut c_void;
    pub fn sift_agg_topn_explain(
        es: *mut c_void,
        keys: *const c_void,
        bound: i64,
        prefix: bool,
        ties: bool,
    );
    pub fn sift_agg_type_native(typid: u32) -> bool;
    pub fn sift_agg_union_day_shifts(
        exprs: *mut *mut c_void,
        narms: c_int,
        shifts: *mut *mut c_void,
        base_out: *mut *mut c_void,
    ) -> bool;
    pub fn sift_agg_unique_key(
        relid: u32,
        varno: u32,
        nkey: c_int,
        nord: c_int,
        keys: *const CSiftAggKey,
    ) -> bool;
    pub fn sift_agg_unique_key_under(
        relid: u32,
        varno: u32,
        nkey: c_int,
        keys: *const CSiftAggKey,
        quals: *const c_void,
    ) -> bool;
    pub fn sift_agg_unnest_elem_qual(p: *const c_void, clause: *mut c_void) -> *mut c_void;
    pub fn sift_agg_unnest_exists_cost(p: *mut c_void) -> f64;
    pub fn sift_agg_unnest_exists_paths(
        root: *mut c_void,
        rel: *mut c_void,
        out: *mut c_void,
        extra: *mut c_void,
        group_exprs: *mut c_void,
    );
    pub fn sift_agg_unnest_exists_seed(p: *mut c_void, extra: *mut c_void) -> bool;
    pub fn sift_agg_unnest_filter_as_case(p: *const c_void, a: *mut c_void) -> *mut c_void;
    pub fn sift_agg_unnest_floor_groups(p: *const c_void, input_rows: f64) -> f64;
    pub fn sift_agg_unnest_length_vars(p: *mut c_void, qual: *mut c_void) -> *mut c_void;
    pub fn sift_agg_unnest_native_wins(p: *const c_void, startup_cost: f64) -> bool;
    pub fn sift_agg_unnest_ready(p: *mut c_void) -> bool;
    pub fn sift_agg_unnest_rows(p: *const c_void, input_rows: f64) -> f64;
    pub fn sift_agg_unnest_test_qual(p: *const c_void, conjunct: *const c_void) -> *mut c_void;
    pub fn sift_agg_unnest_test_ri(p: *const c_void, ri: *const c_void) -> bool;
    pub fn sift_agg_unnest_upper_paths(
        root: *mut c_void,
        input_rel: *mut c_void,
        output_rel: *mut c_void,
        extra: *mut c_void,
    );
    pub fn sift_agg_values_exact(rel: *const CSiftAggRel) -> bool;
    pub fn sift_agg_window_isolates_key(q: *mut c_void, r#ref: u32, key: *mut c_void) -> bool;
    pub fn sift_cte_cols_read(
        q: *mut c_void,
        rti: u32,
        all: bool,
        used: *const c_void,
        all_out: *mut bool,
    ) -> *mut c_void;
    pub fn sift_cte_join_needs_deferred_fence(root: *const c_void) -> bool;
    pub fn sift_cte_pg_cb(
        ctx: *mut c_void,
        op: u32,
        a: u64,
        b: u64,
        c: c_int,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_default_btree_opclass(typ: u32) -> u32;
    pub fn sift_explain_index(es: *mut c_void, indexoid: u32);
    pub fn sift_genkey_supported(typid: u32) -> bool;
    pub fn sift_is_agg_scan_excl_join_filter(cs: *const c_void) -> bool;
    pub fn sift_is_score_expr(expr: *mut c_void, relid: u32, is_max: *mut bool) -> bool;
    pub fn sift_list_hash(l: *const c_void) -> u64;
    pub fn sift_node_hash(n: *const c_void) -> u64;
    pub fn sift_scope_journal_managed(index: u32) -> bool;
    pub fn sift_shared_flatten_join_vars(n: *mut c_void, rtable: *const c_void) -> *mut c_void;
    pub fn sift_store_caps_intersect(
        a: *const c_void,
        b: *const c_void,
        cx: *mut c_void,
    ) -> *const c_void;
    pub fn sift_store_ops_for_oid(relid: u32, is_table: bool) -> *const c_void;
    pub fn sift_store_order_ops(relid: u32, is_table: bool) -> *const c_void;
    pub fn sift_store_table_operand_exact(
        coltype: u32,
        scale: c_int,
        operand: *const c_void,
        eq: bool,
    ) -> bool;
    pub fn sift_text_bytes_equal(collid: u32) -> bool;
    pub fn sift_vn_bind_agg(a: *const c_void, nonempty_groups: bool) -> *mut c_void;
    pub fn sift_vn_derive_of(
        rs: *const CSiftAggResolver,
        e: *const c_void,
        d: *mut CSiftAggDerive,
    ) -> bool;
    pub fn sift_vn_filter_to_case(a: *const c_void) -> *mut c_void;
    pub fn sift_vn_rewrite_aggs_opts(expr: *mut c_void, rewrite: bool) -> *mut c_void;
    pub fn sift_vn_rewrite_target_opts(target: *const c_void, rewrite: bool) -> *mut c_void;
    pub fn sift_vn_rewrite_tlist_opts(tlist: *mut c_void, rewrite: bool) -> *mut c_void;
    pub fn xtime_bound(
        coltype: u32,
        argtype: u32,
        d: usize,
        strat: *mut c_int,
        v: *mut i64,
    ) -> c_int;
}

#[inline]
pub fn p2u<T>(p: *const T) -> u64 {
    p as usize as u64
}

#[inline]
pub fn u2p<T>(u: u64) -> *mut T {
    u as usize as *mut T
}

#[inline]
pub fn node_get(op: u32, a: u64, b: u64) -> [u64; 4] {
    let mut out = [0u64; 4];
    // SAFETY: `sift_pl_node_get` is pure non-throwing struct read.
    unsafe { sift_pl_node_get(op, a, b, out.as_mut_ptr()) };
    out
}

#[inline]
pub fn node_set(op: u32, a: u64, b: u64, c: u64, d: u64) {
    // SAFETY: `sift_pl_node_set` is pure non-throwing struct write.
    unsafe { sift_pl_node_set(op, a, b, c, d) };
}

#[inline]
pub fn pg_try(op: u32, args: &[u64]) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    host_try(|eb| {
        // SAFETY: `sift_pl_pg_try` runs inside `SIFT_HOST_TRY`.
        unsafe { sift_pl_pg_try(op, args.as_ptr(), args.len() as c_int, out.as_mut_ptr(), eb) }
    })?;
    Ok(out)
}

#[inline]
pub fn try_fn(sig: u32, fn_ptr: *mut c_void, args: &[u64]) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    host_try(|eb| {
        // SAFETY: `sift_pl_try_fn` runs inside `SIFT_HOST_TRY`.
        unsafe {
            sift_pl_try_fn(
                sig,
                fn_ptr,
                args.as_ptr(),
                args.len() as c_int,
                out.as_mut_ptr(),
                eb,
            )
        }
    })?;
    Ok(out)
}

#[inline]
pub fn cte_pg(op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    host_try(|eb| {
        // SAFETY: `sift_cte_pg_cb` runs inside `SIFT_HOST_TRY`.
        unsafe { sift_cte_pg_cb(ptr::null_mut(), op, a, b, c, out.as_mut_ptr(), eb) }
    })?;
    Ok(out)
}

pub use super::pg_ops::*;
