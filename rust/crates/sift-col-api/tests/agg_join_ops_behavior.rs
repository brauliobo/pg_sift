//! Unit tests for safe Rust `sift_col_api::agg_join` modules using a mock [`JoinHost`].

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
use sift_col_api::agg_join::host::AggJoinOp;
use std::cell::RefCell;
use std::collections::HashMap;

use sift_col_api::agg_join::common::CMN_EXT_EC_INFO;
use sift_col_api::agg_join::common::date_ts_pair;
use sift_col_api::agg_join::common::dim_hash_bytes_calc;
use sift_col_api::agg_join::common::ec_equates;
use sift_col_api::agg_join::common::is_float_oid;
use sift_col_api::agg_join::common::is_int_oid;
use sift_col_api::agg_join::common::is_text_oid;
use sift_col_api::agg_join::common::join_for_clauses;
use sift_col_api::agg_join::common::key_type_ok;
use sift_col_api::agg_join::common::key_types_agree;
use sift_col_api::agg_join::common::std_ec_ops;
use sift_col_api::agg_join::host::{
    CLS_I64, CLS_NONE, FN_DATERANGE_3, FN_INT4RANGE_3, JM_ANTI_EQUI, JM_FULL_EQUI, JM_INNER_EQUI, JM_LEFT_EQUI,
    JM_RANGE_ANTI, JM_RANGE_LEFT, JM_RANGE_RIGHT, JM_RANGE_SEMI, JM_RANGE_SMALL, JM_RIGHT_EQUI, JM_SEMI_EQUI, JoinHost,
    NTAG_CONST, NTAG_OPEXPR, NTAG_PARAM, NTAG_RELABEL, OID_DATERANGE, OID_INT4RANGE, PG_JOIN_ANTI, PG_JOIN_FULL,
    PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_JOIN_RIGHT_ANTI, RelSet, join_keeps_side, star_chunks,
    star_emptied_by_dim, star_filters, star_keeps_fact, star_period, star_preserves_dim, star_preserves_only_dim,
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
use sift_col_api::agg_join::pairs::column_free_safe;
use sift_col_api::agg_join::period::equi_mode;
use sift_col_api::agg_join::period::period_mode;
use sift_col_api::agg_join::period::range_of;
use sift_col_api::agg_join::rels::note_try_fact_call;
use sift_col_api::agg_join::rels::path_raises_lookup;
use sift_col_api::agg_join::rels::path_raises_store;
use sift_col_api::agg_join::rels::reset_plan_rels_if;
use sift_col_api::agg_join::rels::test_try_fact_calls;

#[derive(Default)]
struct MockHost {
    bms: HashMap<u64, Vec<u32>>,
    lists_ptr: HashMap<u64, Vec<u64>>,
    lists_oid: HashMap<u64, Vec<u32>>,
    tags: HashMap<u64, u32>,
    opno: HashMap<u64, u32>,
    rinfo_clause: HashMap<u64, u64>,
    root_rels: HashMap<i32, u64>,
    rel_joininfo: HashMap<u64, u64>,
    relabel_arg: HashMap<u64, u64>,
    param_kind: HashMap<u64, u32>,
    text_bytes_eq: bool,
    image_key: bool,
    sift_class: u32,
    ec_non_child: u64,
    ec_opfs: u64,
    ec_sources: u64,
    seen_clauses: RefCell<Vec<u64>>,
}

impl JoinHost for MockHost {
    type Error = &'static str;

    fn pg(&self, op: u32, a: u64, _b: u64, c: i32) -> Result<[u64; 4], Self::Error> {
        let mut out = [0u64; 4];
        match AggJoinOp::from_raw(op) {
            Some(AggJoinOp::BmsChunk) => {
                if let Some(mems) = self.bms.get(&a) {
                    for &m in mems {
                        if (m as i32) < c {
                            continue;
                        }
                        if (m as i32) >= c + 192 {
                            out[3] = m as u64;
                            break;
                        }
                        let off = (m as i32 - c) as usize;
                        out[off >> 6] |= 1u64 << (off & 63);
                    }
                }
            }
            Some(AggJoinOp::ListLen) => {
                if let Some(v) = self.lists_ptr.get(&a) {
                    out[0] = v.len() as u64;
                } else if let Some(v) = self.lists_oid.get(&a) {
                    out[0] = v.len() as u64;
                }
            }
            Some(AggJoinOp::ListNthPtr) => {
                out[0] = self.lists_ptr[&a][c as usize];
            }
            Some(AggJoinOp::ListNthOid) => {
                out[0] = self.lists_oid[&a][c as usize] as u64;
            }
            Some(AggJoinOp::NodeTag) => {
                out[0] = self.tags.get(&a).copied().unwrap_or(0) as u64;
            }
            Some(AggJoinOp::OpexprInfo) => {
                out[0] = self.opno.get(&a).copied().unwrap_or(0) as u64;
                out[1] = 2;
            }
            Some(AggJoinOp::RinfoInfo) => {
                out[0] = self.rinfo_clause.get(&a).copied().unwrap_or(0);
            }
            Some(AggJoinOp::RootRel) => {
                out[0] = self.root_rels.get(&c).copied().unwrap_or(0);
            }
            Some(AggJoinOp::RelsJoininfo) => {
                out[0] = self.rel_joininfo.get(&a).copied().unwrap_or(0);
            }
            Some(AggJoinOp::TextBytesEqual) => out[0] = u64::from(self.text_bytes_eq),
            Some(AggJoinOp::ImageKeyType) => out[0] = u64::from(self.image_key),
            Some(AggJoinOp::SiftClass) => out[0] = self.sift_class as u64,
            Some(AggJoinOp::ParamInfo) => out[0] = self.param_kind.get(&a).copied().unwrap_or(0) as u64,
            Some(AggJoinOp::WalkExprChildren) => {
                out[0] = self.relabel_arg.get(&a).copied().unwrap_or(0);
            }
            _ => {}
        }
        Ok(out)
    }

    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        _c: i32,
        _in_u64: &[u64],
        _in_i32: &[i32],
        _io_u8: &mut [u8],
    ) -> Result<[u64; 4], Self::Error> {
        let mut out = [0u64; 4];
        match op {
            CMN_EXT_EC_INFO => {
                if b == 0 {
                    out[0] = self.ec_non_child;
                } else {
                    out[0] = self.ec_opfs;
                    out[1] = self.ec_sources;
                }
            }
            101 => {
                self.seen_clauses.borrow_mut().push(a);
                out[0] = 1;
            }
            _ => {}
        }
        Ok(out)
    }
}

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

    let mut h = MockHost {
        text_bytes_eq: true,
        image_key: false,
        sift_class: CLS_I64,
        ec_non_child: 2,
        ec_opfs: 10,
        ec_sources: 20,
        ..Default::default()
    };
    assert!(key_types_agree(&h, INT4OID, INT8OID, 0).unwrap());
    assert!(key_types_agree(&h, TEXTOID, VARCHAROID, 100).unwrap());
    assert!(key_types_agree(&h, DATEOID, TIMESTAMPOID, 0).unwrap());
    assert!(key_types_agree(&h, BOOLOID, BOOLOID, 0).unwrap());
    assert!(key_types_agree(&h, NUMERICOID, NUMERICOID, 0).unwrap());
    assert!(!key_types_agree(&h, INT4OID, TEXTOID, 0).unwrap());
    assert!(key_type_ok(&h, INT8OID).unwrap());
    h.sift_class = CLS_NONE;
    assert!(!key_type_ok(&h, 9999).unwrap());
    h.image_key = true;
    assert!(key_type_ok(&h, 9999).unwrap());

    assert!(ec_equates(&h, 1).unwrap());
    h.lists_oid.insert(10, vec![1976]);
    h.lists_ptr.insert(20, vec![100]);
    h.rinfo_clause.insert(100, 200);
    h.tags.insert(200, NTAG_OPEXPR);
    h.opno.insert(200, 96);
    assert!(std_ec_ops(&h, 1).unwrap());
    h.opno.insert(200, FIRST_NORMAL_OID);
    assert!(!std_ec_ops(&h, 1).unwrap());

    // Clause dedup across two relations sharing RestrictInfo 500
    h.bms.insert(1, vec![1, 2]);
    h.root_rels.insert(1, 1001);
    h.root_rels.insert(2, 1002);
    h.rel_joininfo.insert(1001, 30);
    h.rel_joininfo.insert(1002, 31);
    h.lists_ptr.insert(30, vec![500, 501]);
    h.lists_ptr.insert(31, vec![501, 502]);
    assert!(join_for_clauses(&h, 99, 1).unwrap());
    assert_eq!(*h.seen_clauses.borrow(), vec![500, 501, 502]);
}

#[test]
fn period_mappings_and_column_free_safe() {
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

    let mut h = MockHost::default();
    h.tags.insert(10, NTAG_CONST);
    h.tags.insert(11, NTAG_RELABEL);
    h.relabel_arg.insert(11, 10);
    h.tags.insert(12, NTAG_PARAM);
    h.param_kind.insert(12, 0); // PARAM_EXTERN
    h.tags.insert(13, NTAG_PARAM);
    h.param_kind.insert(13, 1); // PARAM_EXEC
    assert!(column_free_safe(&h, 10).unwrap());
    assert!(column_free_safe(&h, 11).unwrap());
    assert!(column_free_safe(&h, 12).unwrap());
    assert!(!column_free_safe(&h, 13).unwrap());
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

    let h = MockHost::default();
    reset_plan_rels_if(0);
    assert_eq!(path_raises_lookup(&h, 777, 10, 20).unwrap(), None);
    path_raises_store(&h, 777, 10, 20, true).unwrap();
    assert_eq!(path_raises_lookup(&h, 777, 10, 20).unwrap(), Some(true));
    assert_eq!(path_raises_lookup(&h, 777, 10, 21).unwrap(), None);
    reset_plan_rels_if(777);
    assert_eq!(path_raises_lookup(&h, 777, 10, 20).unwrap(), None);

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
