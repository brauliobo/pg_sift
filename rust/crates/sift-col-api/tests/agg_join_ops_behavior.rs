use sift_abi::pg::BOOLOID;
use sift_abi::pg::DATEOID;
use sift_abi::pg::FIRST_NORMAL_OID;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::NUMERICOID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::VARCHAROID;

use sift_col_api::agg_join::common::date_ts_pair;
use sift_col_api::agg_join::common::dim_hash_bytes_calc;
use sift_col_api::agg_join::common::ec_equates;
use sift_col_api::agg_join::common::is_float_oid;
use sift_col_api::agg_join::common::is_int_oid;
use sift_col_api::agg_join::common::is_text_oid;
use sift_col_api::agg_join::common::join_for_clauses;
use sift_col_api::agg_join::common::std_ec_ops;
use sift_col_api::agg_join::common::{KeyComparison, dense_span, key_comparison, native_key_class};
use sift_col_api::agg_join::host::{
    CLS_I64, CLS_NONE, FN_DATERANGE_3, FN_INT4RANGE_3, JM_ANTI_EQUI, JM_FULL_EQUI, JM_INNER_EQUI, JM_LEFT_EQUI,
    JM_RANGE_ANTI, JM_RANGE_LEFT, JM_RANGE_RIGHT, JM_RANGE_SEMI, JM_RANGE_SMALL, JM_RIGHT_EQUI, JM_SEMI_EQUI,
    OID_DATERANGE, OID_INT4RANGE, PG_JOIN_ANTI, PG_JOIN_FULL, PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT,
    PG_JOIN_RIGHT_ANTI, RelSet, join_keeps_side, star_chunks, star_emptied_by_dim, star_filters, star_keeps_fact,
    star_period, star_preserves_dim, star_preserves_only_dim,
};
use sift_col_api::agg_join::host_ops::{
    AccumLookupReadsArgs, FOUND_MAX_PROBES, accum_lookup_reads, batch_active_word, found_collect_probes,
    found_filter_present, found_pay_cols_match, found_serves,
};
use sift_col_api::agg_join::join_path::JoinPathCostIn;
use sift_col_api::agg_join::join_path::compute_join_path_costs;
use sift_col_api::agg_join::join_path::is_outer_join;
use sift_col_api::agg_join::join_path::key_family;
use sift_col_api::agg_join::join_path::shape_type;
use sift_col_api::agg_join::period::equi_mode;
use sift_col_api::agg_join::period::period_mode;
use sift_col_api::agg_join::period::range_of;
use sift_col_api::agg_join::rels::PathChecks;
use sift_col_api::agg_join::rels::note_try_fact_call;
use sift_col_api::agg_join::rels::test_try_fact_calls;

#[test]
fn relset_low_and_high_operations() {
    let mut a = RelSet::empty();
    assert!(a.is_empty());
    a.insert(1);
    a.insert(65);
    a.insert(300);
    assert_eq!(a.len(), 3);
    assert!(!a.is_singleton());
    assert!(a.contains(1) && a.contains(65) && a.contains(300));
    assert_eq!(a.members(), vec![1, 65, 300]);

    let b = RelSet::singleton(300);
    assert_eq!(b.singleton_member(), Some(300));
    assert!(a.overlaps(&b));
    assert!(b.is_subset(&a));
    assert_eq!(a.intersect(&b), b);
    let diff = a.difference(&b);
    assert_eq!(diff.members(), vec![1, 65]);
    assert!(!diff.overlaps(&b));
}

#[test]
fn mode_and_join_side_predicates() {
    assert!(star_period(JM_RANGE_SMALL) && star_period(JM_RANGE_LEFT));
    assert!(!star_period(JM_INNER_EQUI));
    assert!(star_filters(JM_SEMI_EQUI) && star_filters(JM_RANGE_ANTI));
    assert!(star_preserves_dim(JM_RIGHT_EQUI) && star_preserves_dim(JM_FULL_EQUI));
    assert!(star_preserves_only_dim(JM_RIGHT_EQUI) && !star_preserves_only_dim(JM_FULL_EQUI));
    assert!(star_emptied_by_dim(JM_INNER_EQUI) && star_emptied_by_dim(JM_RANGE_SEMI));
    assert!(star_keeps_fact(JM_LEFT_EQUI) && star_keeps_fact(JM_RANGE_LEFT));
    assert!(star_chunks(JM_INNER_EQUI, true));
    assert!(!star_chunks(JM_LEFT_EQUI, true));
    assert!(!star_chunks(JM_RANGE_LEFT, false));

    assert!(join_keeps_side(PG_JOIN_LEFT, true) && !join_keeps_side(PG_JOIN_LEFT, false));
    assert!(join_keeps_side(PG_JOIN_RIGHT, false) && !join_keeps_side(PG_JOIN_RIGHT, true));
    assert!(join_keeps_side(PG_JOIN_FULL, true) && join_keeps_side(PG_JOIN_FULL, false));
    assert!(join_keeps_side(PG_JOIN_ANTI, true) && join_keeps_side(PG_JOIN_RIGHT_ANTI, false));
    assert!(!join_keeps_side(PG_JOIN_INNER, true));
}

#[test]
fn common_key_types_ec_and_clause_dedup() {
    assert!(is_text_oid(TEXTOID) && is_text_oid(VARCHAROID) && !is_text_oid(INT4OID));
    assert!(is_int_oid(INT2OID) && is_int_oid(INT4OID) && is_int_oid(INT8OID));
    assert!(is_float_oid(FLOAT4OID) && is_float_oid(FLOAT8OID));
    assert!(date_ts_pair(DATEOID, TIMESTAMPOID) && date_ts_pair(TIMESTAMPOID, DATEOID));
    assert_eq!(dim_hash_bytes_calc(100.0, 12), 6000.0);

    use KeyComparison::*;
    for (f, d, want) in [
        (INT4OID, INT8OID, Compatible),
        (TEXTOID, VARCHAROID, Text),
        (DATEOID, TIMESTAMPOID, Compatible),
        (BOOLOID, BOOLOID, Compatible),
        (NUMERICOID, NUMERICOID, Compatible),
        (INT4OID, TEXTOID, Incompatible),
        (9999, 9999, Image),
    ] {
        assert_eq!(key_comparison(f, d), want);
    }
    assert!(native_key_class(CLS_I64));
    assert!(!native_key_class(CLS_NONE));
    for (bytes, want) in [(-1., (0., true)), (12000., (200., false)), (12001., (0., true))] {
        assert_eq!(dense_span(100., 12, 200., bytes), want);
    }
    assert!(ec_equates([false, true, false]));
    assert!(!ec_equates([true, false]));
    assert!(std_ec_ops([1976], [Some(96)]));
    assert!(!std_ec_ops([1976], [Some(FIRST_NORMAL_OID)]));
    assert!(!std_ec_ops([1976], [None]));
    assert!(!std_ec_ops([FIRST_NORMAL_OID], [Some(96)]));
    let clauses = [[500, 501], [501, 502]];
    assert_eq!(join_for_clauses(clauses.into_iter().flatten()).collect::<Vec<_>>(), [500, 501, 502]);
}

#[test]
fn period_mappings() {
    use sift_col_api::agg_join::period::{bound_strategy, range_operand};
    for (strategy, upper, inclusive) in [(1, true, false), (2, true, true), (4, false, true), (5, false, false)] {
        assert_eq!(bound_strategy(strategy, false), Some((upper, inclusive)));
        assert_eq!(bound_strategy(strategy, true), Some((!upper, inclusive)));
    }
    assert_eq!(bound_strategy(3, false), None);
    assert_eq!(range_operand(3889), Some(true));
    assert_eq!(range_operand(3891), Some(false));
    assert_eq!(range_operand(0), None);
    assert_eq!(range_of(DATEOID), (OID_DATERANGE, FN_DATERANGE_3));
    assert_eq!(range_of(INT4OID), (OID_INT4RANGE, FN_INT4RANGE_3));
    assert_eq!(range_of(TEXTOID), (0, 0));

    for (eq, per) in [
        (JM_INNER_EQUI, JM_RANGE_SMALL),
        (JM_LEFT_EQUI, JM_RANGE_LEFT),
        (JM_SEMI_EQUI, JM_RANGE_SEMI),
        (JM_ANTI_EQUI, JM_RANGE_ANTI),
        (JM_RIGHT_EQUI, JM_RANGE_RIGHT),
    ] {
        assert_eq!(period_mode(eq), per);
        assert_eq!(equi_mode(per), eq);
    }
}

#[test]
fn join_path_costs_and_rels_cache() {
    assert_eq!(key_family(INT2OID), INT8OID);
    assert_eq!(key_family(FLOAT4OID), FLOAT8OID);
    assert_eq!(key_family(VARCHAROID), TEXTOID);
    assert!(is_outer_join(PG_JOIN_LEFT) && !is_outer_join(PG_JOIN_INNER));
    assert_eq!(shape_type(PG_JOIN_FULL), 3);

    let costs = compute_join_path_costs(&JoinPathCostIn {
        build_bytes: 1024.0,
        hash_mem_bytes: 64 * 1024 * 1024,
        nparts: 1.0,
        probe_bytes: 4096.0,
        blcksz: 8192.0,
        seq_page_cost: 1.0,
        cpu_tuple_cost: 0.01,
        cpu_operator_cost: 0.0025,
        disable_cost: 1e10,
        nequi: 1,
        vec_child: true,
        dis_hj: false,
        op_startup: 0.0,
        op_total: 100.0,
        op_rows: 1000.0,
        ip_total: 10.0,
        ip_rows: 100.0,
        out_rows: 500.0,
    });
    assert!(costs.startup > 10.0);
    assert!(costs.total > costs.startup);

    let mut search = PathChecks::default();
    assert_eq!(search.get(10, 20), None);
    search.record(10, 20, true);
    assert_eq!(search.get(10, 20), Some(true));
    assert_eq!(search.get(10, 21), None);
    let next_search = PathChecks::default();
    assert_eq!(next_search.get(10, 20), None);

    let _ = test_try_fact_calls(true);
    note_try_fact_call();
    note_try_fact_call();
    assert_eq!(test_try_fact_calls(true), 2);
    assert_eq!(test_try_fact_calls(false), 0);
}

#[test]
fn host_ops_found_and_lookup_stats() {
    assert!(found_serves(true, true, false, false, false));
    assert!(!found_serves(true, true, true, false, false));
    assert!(found_pay_cols_match(&[2, 2, 2], 2));
    assert!(!found_pay_cols_match(&[2, 3], 2));

    let keys = [10, 20, 30, 40];
    let kept = [true, false, true, false];
    let mut probes = [0i64; 4];
    assert_eq!(found_collect_probes(&keys, &kept, &mut probes), Some(2));
    assert_eq!(&probes[..2], &[20, 40]);

    let mut present = [0i64; 4];
    let n = found_filter_present(&keys, &kept, &[false, true], &mut present);
    assert_eq!(n, 3);
    assert_eq!(&present[..3], &[10, 30, 40]);

    // Exceeding FOUND_MAX_PROBES returns None
    let many_keys = vec![1i64; (FOUND_MAX_PROBES as usize) + 1];
    let none_kept = vec![false; (FOUND_MAX_PROBES as usize) + 1];
    assert_eq!(found_collect_probes(&many_keys, &none_kept, &mut []), None);

    let (mut rd, mut ld, mut ix) = (0.0, 0.0, 0.0);
    accum_lookup_reads(AccumLookupReadsArgs {
        is_table_or_index_scan: true,
        is_index_scan: true,
        ntuples: 10.0,
        nfiltered1: 2.0,
        nfiltered2: 3.0,
        nloops: 4.0,
        read: &mut rd,
        loaded: &mut ld,
        index_scans: &mut ix,
    });
    assert_eq!((rd, ld, ix), (15.0, 10.0, 4.0));

    assert_eq!(batch_active_word(true, 0, 0, 1, 5), 0b11111);
    assert_eq!(batch_active_word(false, 0xaa, 0, 1, 5), 0xaa);
}

/// The same set as `IS_OUTER_JOIN` of PostgreSQL 17 and later: a pushed down clause of these joins is a filter above the join.
#[test]
fn outer_joins_are_the_ones_that_keep_unmatched_rows() {
    let outer = [PG_JOIN_LEFT, PG_JOIN_FULL, PG_JOIN_RIGHT, PG_JOIN_ANTI, PG_JOIN_RIGHT_ANTI];
    let kinds: Vec<i32> = (0..10).filter(|&kind| is_outer_join(kind)).collect();
    assert_eq!(kinds, outer);
}

#[test]
fn join_candidates_respect_shape_and_target_limits() {
    use sift_col_api::agg_join::join_path::{outputs_inner, parallel_kind, supported_shape, targets_fit};
    for (kind, parallel, inner) in
        [(0, true, true), (1, true, true), (2, true, false), (3, true, false), (4, false, true), (5, false, true)]
    {
        assert_eq!((parallel_kind(kind), outputs_inner(kind)), (parallel, inner));
    }
    assert!(supported_shape(shape_type(PG_JOIN_FULL)));
    assert!(!supported_shape(shape_type(PG_JOIN_RIGHT_ANTI)));
    assert!(targets_fit([64; 3]));
    for side in 0..3 {
        let mut columns = [1; 3];
        columns[side] = 65;
        assert!(!targets_fit(columns));
    }
}
