//! Unit tests for `sift_vec::scope_plan_ops` covering spec codec, input layout,
//! period interval math, CASE span splitting, path costing, cover selection,
//! key/bin-filter rules, route ranking/dedup, list-cube/dim-expr helpers,
//! key-side tree verification, and mock-host walkers.

use std::cell::RefCell;
use std::collections::HashMap;

use sift_vec::scope_plan::OID_DATE;
use sift_vec::scope_plan::OID_TIMESTAMP;
use sift_vec::scope_plan::OID_TIMESTAMPTZ;
use sift_vec::scope_plan::ScopeHost;
use sift_vec::scope_plan::cover_engine::run_outer_join;
use sift_vec::scope_plan::periods_math::PG_DATE_NOBEGIN;
use sift_vec::scope_plan::periods_math::PG_DATE_NOEND;
use sift_vec::scope_plan::periods_math::PG_END_TIMESTAMP;
use sift_vec::scope_plan::periods_math::PG_MIN_TIMESTAMP;
use sift_vec::scope_plan::periods_math::PG_TS_NOBEGIN;
use sift_vec::scope_plan::periods_math::PG_TS_NOEND;
use sift_vec::scope_plan::periods_math::SpanNorm;
use sift_vec::scope_plan::periods_math::TimeBound;
use sift_vec::scope_plan::periods_math::TimeSpan;
use sift_vec::scope_plan::periods_math::bound_finite;
use sift_vec::scope_plan::periods_math::is_valid_date;
use sift_vec::scope_plan::periods_math::norm_span;
use sift_vec::scope_plan::periods_math::refine_span_by_arms;
use sift_vec::scope_plan::periods_math::span_before;
use sift_vec::scope_plan::periods_math::span_contains;
use sift_vec::scope_plan::periods_math::span_nonempty;
use sift_vec::scope_plan::periods_math::spans_pairwise_disjoint;
use sift_vec::scope_plan::periods_math::step_bound;
use sift_vec::scope_plan::periods_math::tighten_hi;
use sift_vec::scope_plan::periods_math::tighten_lo;
use sift_vec::scope_plan::rewrite_keyrels::run_stmt_has;
use sift_vec::scope_plan::spec_codec::InputLayoutError;
use sift_vec::scope_plan::spec_codec::InputLayoutParams;
use sift_vec::scope_plan::spec_codec::compute_input_layout;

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

impl ScopeHost for MockHost {
    type Error = ();

    fn node_tag(&self, _: u64, _: u64) -> Result<[u64; 4], Self::Error> {
        unreachable!()
    }
    fn slist_len(&self, l: u64) -> Result<i32, Self::Error> {
        Ok(self.lists.borrow().get(&l).map_or(0, |v| v.len() as i32))
    }
    fn slist_nth(&self, l: u64, i: i32) -> Result<u64, Self::Error> {
        Ok(self.lists.borrow()[&l][i as usize])
    }
    fn slist_nth_int(&self, _: u64, _: i32) -> Result<i32, Self::Error> {
        unreachable!()
    }
    fn slist_append(&self, _: u64, _: u64) -> Result<u64, Self::Error> {
        unreachable!()
    }
    fn slist_concat(&self, _: u64, _: u64) -> Result<u64, Self::Error> {
        unreachable!()
    }
    fn slist_concat_copy(&self, _: u64, _: u64) -> Result<u64, Self::Error> {
        unreachable!()
    }
    fn slist_make1(&self, _: u64) -> Result<u64, Self::Error> {
        unreachable!()
    }
    fn slist_member(&self, _: u64, _: u64) -> Result<bool, Self::Error> {
        unreachable!()
    }
    fn slist_member_int(&self, _: u64, _: i32) -> Result<bool, Self::Error> {
        unreachable!()
    }
    fn slist_free(&self, _: u64) -> Result<(), Self::Error> {
        unreachable!()
    }
    fn slist_make1_int(&self, _: i32) -> Result<u64, Self::Error> {
        unreachable!()
    }
    fn sbms_next(&self, _: u64, _: i32) -> Result<i32, Self::Error> {
        unreachable!()
    }
    fn sbms_has(&self, _: u64, _: i32) -> Result<bool, Self::Error> {
        unreachable!()
    }
    fn sbms_overlap(&self, _: u64, _: u64) -> Result<bool, Self::Error> {
        unreachable!()
    }
    fn sbms_subset(&self, _: u64, _: u64) -> Result<bool, Self::Error> {
        unreachable!()
    }
    fn sbms_free(&self, _: u64) -> Result<(), Self::Error> {
        unreachable!()
    }
    fn sbms_count(&self, _: u64) -> Result<i32, Self::Error> {
        unreachable!()
    }
    fn sbms_del(&self, _: u64, _: i32) -> Result<u64, Self::Error> {
        unreachable!()
    }
    fn sbms_copy(&self, _: u64) -> Result<u64, Self::Error> {
        unreachable!()
    }
    fn sbms_union(&self, _: u64, _: u64) -> Result<u64, Self::Error> {
        unreachable!()
    }
    fn sbms_empty(&self, _: u64) -> Result<bool, Self::Error> {
        unreachable!()
    }
    fn variable(&self, _: u64, _: i32) -> Result<[u64; 4], Self::Error> {
        unreachable!()
    }
    fn constant(&self, _: u64, _: i32) -> Result<[u64; 4], Self::Error> {
        unreachable!()
    }
    fn expression(&self, _: u64, _: u64, _: i32) -> Result<[u64; 4], Self::Error> {
        unreachable!()
    }
    fn node_fields(&self, a: u64, _: u64, c: i32) -> Result<[u64; 4], Self::Error> {
        assert_eq!(c, 21);
        Ok([self.sjs.get(&a).copied().unwrap_or(0), 0, 0, 0])
    }
    fn query_fields(&self, _: u64, _: i32) -> Result<[u64; 4], Self::Error> {
        unreachable!()
    }
    fn range_table(&self, _: u64, _: i32) -> Result<[u64; 4], Self::Error> {
        unreachable!()
    }
    fn relation(&self, _: u64, _: i32) -> Result<[u64; 4], Self::Error> {
        unreachable!()
    }
    fn equivalence(&self, _: u64, _: i32) -> Result<[u64; 4], Self::Error> {
        unreachable!()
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

#[test]
fn read_price_partial_month_distinct_costing() {
    use sift_vec::scope_plan::path_engine::{ReadPriceIn, read_price_compute};

    let base = ReadPriceIn {
        cold: 0.0,
        parts: 0.0,
        sum_pages: 16_256.0,
        fact_pages: 25_000.0,
        nkeys: 1.0,
        nperiods: 0,
        cpu_operator_cost: 0.0025,
        cpu_tuple_cost: 0.01,
        random_page_cost: 4.0,
        has_key_state: true,
        published: true,
        dirty_members: 0,
        dirty_lookup_pages: 0.0,
        member_ndv: 200.0,
        topk: false,
        want_dist_days: false,
        dist_day_members: 0.0,
        dist_day_periods: 0,
    };
    let (st, cal_tot) = read_price_compute(base);
    assert_eq!(st, 0.0);
    assert!((cal_tot - 1.0).abs() < 1e-9);

    let mut large = base;
    large.want_dist_days = true;
    large.dist_day_members = 19_141.0;
    let (_, warm_tot) = read_price_compute(large);
    assert!(
        warm_tot > 2_000.0 && warm_tot < 10_000.0,
        "warm_tot={warm_tot}"
    );

    large.cold = 1.0;
    let (_, cold_tot) = read_price_compute(large);
    assert!(
        cold_tot > warm_tot && cold_tot < 10_000.0,
        "cold_tot={cold_tot}"
    );

    let mut small = base;
    small.want_dist_days = true;
    small.dist_day_members = 5.0;
    let (_, small_tot) = read_price_compute(small);
    assert!(small_tot < 100.0, "small_tot={small_tot}");

    let mut tiny_sum = base;
    tiny_sum.sum_pages = 8.0;
    tiny_sum.want_dist_days = true;
    tiny_sum.dist_day_members = 500.0;
    let (_, tiny_tot) = read_price_compute(tiny_sum);
    assert!(tiny_tot < 1_300.0, "tiny_tot={tiny_tot}");
}
