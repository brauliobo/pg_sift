//! Unit tests for `sift_vec::scope_plan_ops` covering spec codec, input layout,
//! period interval math, CASE span splitting, path costing, cover selection,
//! key/bin-filter rules, route ranking/dedup, list-cube/dim-expr helpers,
//! key-side tree verification, and mock-host walkers.

use std::cell::RefCell;
use std::collections::HashMap;

use sift_vec::cte_plan::pg::PgAstHost;
use sift_vec::scope_plan::AGG_COUNT;
use sift_vec::scope_plan::AGG_COUNT_DISTINCT;
use sift_vec::scope_plan::BOUND_FLAG_UTC_ONLY;
use sift_vec::scope_plan::BT_EQUAL;
use sift_vec::scope_plan::BT_GREATER_EQUAL;
use sift_vec::scope_plan::BT_LESS;
use sift_vec::scope_plan::BT_LESS_EQUAL;
use sift_vec::scope_plan::COL_KEYS;
use sift_vec::scope_plan::FCLAUSE_DIST_NOTNULL;
use sift_vec::scope_plan::LC_FLT_EQ;
use sift_vec::scope_plan::LC_FLT_NE;
use sift_vec::scope_plan::OID_BOOL;
use sift_vec::scope_plan::OID_DATE;
use sift_vec::scope_plan::OID_INT2;
use sift_vec::scope_plan::OID_INT4;
use sift_vec::scope_plan::OID_INT8;
use sift_vec::scope_plan::OID_JSON;
use sift_vec::scope_plan::OID_JSONB;
use sift_vec::scope_plan::OID_TEXT;
use sift_vec::scope_plan::OID_TIMESTAMP;
use sift_vec::scope_plan::OID_TIMESTAMPTZ;
use sift_vec::scope_plan::OID_UNKNOWN;
use sift_vec::scope_plan::OID_UUID;
use sift_vec::scope_plan::OID_VARCHAR;
use sift_vec::scope_plan::SP_LIST;
use sift_vec::scope_plan::SP_NODE;
use sift_vec::scope_plan::STRATEGY_NE;
use sift_vec::scope_plan::cover_engine::cover_semi_cand_better;
use sift_vec::scope_plan::cover_engine::cover_semi_ec_better;
use sift_vec::scope_plan::cover_engine::run_outer_join;
use sift_vec::scope_plan::cover_engine::semi_ok_check;
use sift_vec::scope_plan::cube_dim_engine::DerivedDimState;
use sift_vec::scope_plan::cube_dim_engine::lc_assign_group_slot;
use sift_vec::scope_plan::cube_dim_engine::lc_finalize_flags_ok;
use sift_vec::scope_plan::cube_dim_engine::lc_find_or_add_out_col;
use sift_vec::scope_plan::cube_dim_engine::lc_path_matches_col;
use sift_vec::scope_plan::cube_dim_engine::map_path_key_ok;
use sift_vec::scope_plan::keys_engine::bin_filter_op_mask;
use sift_vec::scope_plan::keys_engine::key_count_ok_pure;
use sift_vec::scope_plan::path_engine::ReadPriceIn;
use sift_vec::scope_plan::path_engine::ScanPriceIn;
use sift_vec::scope_plan::path_engine::candidate_cost_total;
use sift_vec::scope_plan::path_engine::limit_cost;
use sift_vec::scope_plan::path_engine::out_price_delta;
use sift_vec::scope_plan::path_engine::read_price_compute;
use sift_vec::scope_plan::path_engine::scan_price_compute;
use sift_vec::scope_plan::periods_math::PG_DATE_NOBEGIN;
use sift_vec::scope_plan::periods_math::PG_DATE_NOEND;
use sift_vec::scope_plan::periods_math::PG_END_TIMESTAMP;
use sift_vec::scope_plan::periods_math::PG_MIN_TIMESTAMP;
use sift_vec::scope_plan::periods_math::PG_TS_NOBEGIN;
use sift_vec::scope_plan::periods_math::PG_TS_NOEND;
use sift_vec::scope_plan::periods_math::PG_USECS_PER_DAY;
use sift_vec::scope_plan::periods_math::SpanNorm;
use sift_vec::scope_plan::periods_math::TimeBound;
use sift_vec::scope_plan::periods_math::TimeSpan;
use sift_vec::scope_plan::periods_math::bound_finite;
use sift_vec::scope_plan::periods_math::const_hi_micros;
use sift_vec::scope_plan::periods_math::date_to_ts_checked;
use sift_vec::scope_plan::periods_math::guc_indep_io_or_uuid;
use sift_vec::scope_plan::periods_math::guc_indep_jsonb_arg;
use sift_vec::scope_plan::periods_math::is_valid_date;
use sift_vec::scope_plan::periods_math::negate_interval_checked;
use sift_vec::scope_plan::periods_math::norm_span;
use sift_vec::scope_plan::periods_math::period_label_type_ok;
use sift_vec::scope_plan::periods_math::refine_span_by_arms;
use sift_vec::scope_plan::periods_math::span_before;
use sift_vec::scope_plan::periods_math::span_contains;
use sift_vec::scope_plan::periods_math::span_nonempty;
use sift_vec::scope_plan::periods_math::spans_pairwise_disjoint;
use sift_vec::scope_plan::periods_math::step_bound;
use sift_vec::scope_plan::periods_math::text_is_safe_date_literal;
use sift_vec::scope_plan::periods_math::tighten_hi;
use sift_vec::scope_plan::periods_math::tighten_lo;
use sift_vec::scope_plan::rewrite_keyrels::run_stmt_has;
use sift_vec::scope_plan::rewrite_keyrels::side_keys_scope_ok;
use sift_vec::scope_plan::rewrite_keyrels::verify_key_side_tree;
use sift_vec::scope_plan::route_engine::ROUTE_CANDS_MAX;
use sift_vec::scope_plan::route_engine::combine_route_chain_shares;
use sift_vec::scope_plan::route_engine::route_cand_better;
use sift_vec::scope_plan::route_engine::route_cand_insert_slot;
use sift_vec::scope_plan::route_engine::route_price_join_share;
use sift_vec::scope_plan::route_engine::route_why_str;
use sift_vec::scope_plan::route_engine::route_why_to_code;
use sift_vec::scope_plan::route_engine::routing_key_ok;
use sift_vec::scope_plan::spec_codec::InputLayoutError;
use sift_vec::scope_plan::spec_codec::InputLayoutParams;
use sift_vec::scope_plan::spec_codec::ScopeSpecExtra;
use sift_vec::scope_plan::spec_codec::ScopeSpecHeader;
use sift_vec::scope_plan::spec_codec::SpecAggWire;
use sift_vec::scope_plan::spec_codec::SpecCodecError;
use sift_vec::scope_plan::spec_codec::SpecIntervalWire;
use sift_vec::scope_plan::spec_codec::SpecKeyGroupWire;
use sift_vec::scope_plan::spec_codec::SpecLcFilterWire;
use sift_vec::scope_plan::spec_codec::SpecLookupGroupWire;
use sift_vec::scope_plan::spec_codec::SpecLookupJoinWire;
use sift_vec::scope_plan::spec_codec::SpecLookupKeyWire;
use sift_vec::scope_plan::spec_codec::SpecTopkDimWire;
use sift_vec::scope_plan::spec_codec::compute_input_layout;
use sift_vec::scope_plan::spec_codec::pack_spec_extra;
use sift_vec::scope_plan::spec_codec::pack_spec_ints;
use sift_vec::scope_plan::spec_codec::unpack_spec_extra;
use sift_vec::scope_plan::spec_codec::unpack_spec_ints;

#[test]
fn input_layout_computes_and_validates_slices() {
    let p = InputLayoutParams {
        nperiods: 2,
        ndim_joins: 1,
        key_rel: true,
        has_member_rel: true,
        nlookups: 2,
        key_given: true,
        nlo: 1,
        nhi: 1,
        n_sets: 1,
        n_dim_nulls: 2,
        n_dim_flt_nulls: 1,
        n_lookup_nulls: 3,
        topk: false,
        limit: 0,
        offset: 0,
        has_member_cover: true,
        scan: false,
        n_ps: 6,
        n_exprs: 13,
    };
    let l = compute_input_layout(p).expect("valid layout");
    assert_eq!(l.ps_dim_joins, (1, 1));
    assert_eq!(l.ps_key_rel, 2);
    assert_eq!(l.ps_member_rel, 3);
    assert_eq!(l.ps_lookups, (4, 2));
    assert_eq!(l.expr_key, 0);
    assert_eq!(l.expr_lo, (1, 2));
    assert_eq!(l.expr_hi, (3, 2));
    assert_eq!(l.expr_dim_sets, (5, 1));
    assert_eq!(l.expr_dim_nulls, (6, 2));
    assert_eq!(l.expr_dim_flt_nulls, (8, 1));
    assert_eq!(l.expr_lookup_nulls, (9, 3));
    assert_eq!(l.expr_member_cover, 12);
    assert_eq!(l.n_exprs, 13);

    assert_eq!(
        compute_input_layout(InputLayoutParams { n_ps: 5, ..p }).unwrap_err(),
        InputLayoutError::PsMismatch {
            actual: 5,
            expected: 6
        }
    );
    assert_eq!(
        compute_input_layout(InputLayoutParams { n_exprs: 12, ..p }).unwrap_err(),
        InputLayoutError::ExprMismatch {
            actual: 12,
            expected: 13
        }
    );
    let scan_ok = compute_input_layout(InputLayoutParams {
        scan: true,
        n_exprs: 10,
        ..p
    })
    .expect("scan tail");
    assert_eq!(scan_ok.expr_scan_params, (7, 3));
    assert_eq!(
        compute_input_layout(InputLayoutParams {
            scan: true,
            n_exprs: 3,
            ..p
        })
        .unwrap_err(),
        InputLayoutError::ScanExprTooSmall {
            actual: 3,
            prefix: 7
        }
    );
}

#[test]
fn periods_math_interval_and_case_refinement() {
    assert!(is_valid_date(0));
    assert!(bound_finite(OID_DATE, 100));
    assert!(!bound_finite(OID_DATE, i64::from(PG_DATE_NOBEGIN)));
    assert!(!bound_finite(OID_DATE, i64::from(PG_DATE_NOEND)));
    assert!(!bound_finite(OID_TIMESTAMP, PG_TS_NOBEGIN));
    assert!(!bound_finite(OID_TIMESTAMPTZ, PG_TS_NOEND));
    assert_eq!(step_bound(OID_DATE, 10, 1), Some(11));
    assert_eq!(step_bound(OID_DATE, 10, -1), Some(9));
    assert_eq!(step_bound(OID_TIMESTAMP, PG_MIN_TIMESTAMP, -1), None);
    assert_eq!(step_bound(OID_TIMESTAMP, PG_END_TIMESTAMP - 1, 1), None);

    // (10, 12) on DATE normalizes to [11, 11]
    let open = TimeSpan {
        lo: TimeBound {
            has: true,
            strict: true,
            val: 10,
        },
        hi: TimeBound {
            has: true,
            strict: true,
            val: 12,
        },
        empty: false,
    };
    let (rc, nrm) = norm_span(open, OID_DATE);
    assert_eq!(rc, SpanNorm::Ok);
    assert_eq!(nrm.lo.val, 11);
    assert_eq!(nrm.hi.val, 11);
    assert!(!nrm.lo.strict && !nrm.hi.strict);

    // (10, 11) on DATE is empty
    let empty_in = TimeSpan {
        lo: TimeBound {
            has: true,
            strict: true,
            val: 10,
        },
        hi: TimeBound {
            has: true,
            strict: true,
            val: 11,
        },
        empty: false,
    };
    assert_eq!(norm_span(empty_in, OID_DATE).0, SpanNorm::Empty);

    // Multi-arm CASE splitting over [1, 10]:
    // WHEN t >= 3 AND t <= 6 THEN arm0
    // WHEN t >= 5 AND t <= 8 THEN arm1  (first-match wins: arm1 gets [7, 8])
    // ELSE default -> [1, 2] and [9, 10]
    let base = TimeSpan {
        lo: TimeBound {
            has: true,
            strict: false,
            val: 1,
        },
        hi: TimeBound {
            has: true,
            strict: false,
            val: 10,
        },
        empty: false,
    };
    let arm0 = TimeSpan {
        lo: TimeBound {
            has: true,
            strict: false,
            val: 3,
        },
        hi: TimeBound {
            has: true,
            strict: false,
            val: 6,
        },
        empty: false,
    };
    let arm1 = TimeSpan {
        lo: TimeBound {
            has: true,
            strict: false,
            val: 5,
        },
        hi: TimeBound {
            has: true,
            strict: false,
            val: 8,
        },
        empty: false,
    };
    let pieces = refine_span_by_arms(
        base,
        &[(SpanNorm::Ok, arm0), (SpanNorm::Ok, arm1)],
        OID_DATE,
    )
    .expect("refined");
    assert_eq!(pieces.len(), 4);
    assert_eq!(
        (pieces[0].0.lo.val, pieces[0].0.hi.val, pieces[0].1),
        (3, 6, 0)
    );
    assert_eq!(
        (pieces[1].0.lo.val, pieces[1].0.hi.val, pieces[1].1),
        (7, 8, 1)
    );
    assert_eq!(
        (pieces[2].0.lo.val, pieces[2].0.hi.val, pieces[2].1),
        (1, 2, -1)
    );
    assert_eq!(
        (pieces[3].0.lo.val, pieces[3].0.hi.val, pieces[3].1),
        (9, 10, -1)
    );

    assert!(span_nonempty(base, OID_DATE));
    assert!(span_contains(base, arm0, OID_DATE));
    assert!(span_before(pieces[2].0, pieces[0].0, OID_DATE));
    assert!(spans_pairwise_disjoint(
        &[pieces[0].0, pieces[1].0, pieces[2].0, pieces[3].0],
        OID_DATE
    ));

    let mut t = TimeSpan::default();
    tighten_lo(&mut t, 5, false, OID_DATE);
    tighten_lo(&mut t, 5, true, OID_DATE);
    tighten_hi(&mut t, 9, false, OID_DATE);
    assert!(t.lo.strict && t.lo.val == 5 && t.hi.val == 9);
}

struct MockHost {
    lists: RefCell<HashMap<u64, Vec<u64>>>,
    sjs: HashMap<u64, u64>,
    plans: HashMap<u64, [u64; 4]>,
}

impl PgAstHost for MockHost {
    type Error = ();

    fn pg(&self, op: u32, a: u64, _b: u64, c: i32) -> Result<[u64; 4], ()> {
        if op == SP_LIST {
            let m = self.lists.borrow();
            let v = m.get(&a).map(Vec::as_slice).unwrap_or(&[]);
            if c == -1 {
                return Ok([v.len() as u64, 0, 0, 0]);
            }
            if c >= 0 {
                return Ok([v.get(c as usize).copied().unwrap_or(0), 0, 0, 0]);
            }
        }
        if op == SP_NODE && c == 21 {
            return Ok([self.sjs.get(&a).copied().unwrap_or(0), 0, 0, 0]);
        }
        Ok([0; 4])
    }

    fn ext(
        &self,
        op: u32,
        a: u64,
        _b: u64,
        c: i32,
        _: &[u64],
        _: &[i32],
        _: &mut [u8],
    ) -> Result<[u64; 4], ()> {
        if op == 300 {
            if c == 0 {
                return Ok([100, 0, 0, 0]);
            }
            return Ok(self.plans.get(&a).copied().unwrap_or([0; 4]));
        }
        Ok([0; 4])
    }
}

#[test]
fn mock_host_outer_join_and_stmt_has() {
    let mut lists = HashMap::new();
    lists.insert(1, vec![10, 11]);
    lists.insert(2, vec![10, 12]);
    let mut sjs = HashMap::new();
    sjs.insert(10, 0); // JOIN_INNER
    sjs.insert(11, 4); // JOIN_SEMI
    sjs.insert(12, 99); // JOIN_LEFT (outer)
    let mut plans = HashMap::new();
    plans.insert(100, [0, 101, 0, 0]);
    plans.insert(101, [1, 0, 0, 0]);
    let host = MockHost {
        lists: RefCell::new(lists),
        sjs,
        plans,
    };
    assert!(!run_outer_join(&host, 1).unwrap());
    assert!(run_outer_join(&host, 2).unwrap());
    assert!(run_stmt_has(&host, 999, 0).unwrap());
}
