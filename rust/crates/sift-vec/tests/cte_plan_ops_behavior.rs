//! Behavior and edge-case tests for `sift_vec::cte_plan_ops` (safe Rust CTE
//! read/left/series engines, lateral inline/mapping/placement logic, and
//! top-level aggregate plan costing/validation).

use core::cell::RefCell;
use std::collections::HashMap;

use sift_vec::cte_plan::JOIN_KIND_FULL;
use sift_vec::cte_plan::JOIN_KIND_INNER;
use sift_vec::cte_plan::JOIN_KIND_LEFT;
use sift_vec::cte_plan::JOIN_KIND_RIGHT;
use sift_vec::cte_plan::QF_FROM_EMPTY;
use sift_vec::cte_plan::QF_FROM_ONE;
use sift_vec::cte_plan::QF_FROM_ONE_FN;
use sift_vec::cte_plan::QF_FROM_ONE_JOIN;
use sift_vec::cte_plan::QF_FROM_ONE_REF;
use sift_vec::cte_plan::QF_GSETS;
use sift_vec::cte_plan::QF_HAS_AGGS;
use sift_vec::cte_plan::QF_HAS_JT;
use sift_vec::cte_plan::QF_JT_QUALS;
use sift_vec::cte_plan::QF_LIMIT;
use sift_vec::cte_plan::QF_LIMIT_OPT_COUNT;
use sift_vec::cte_plan::QF_RTABLE_EMPTY;
use sift_vec::cte_plan::QF_RTABLE_ONE;
use sift_vec::cte_plan::QF_RTABLE_THREE;
use sift_vec::cte_plan::QF_SELECT;
use sift_vec::cte_plan::QF_SETOP;
use sift_vec::cte_plan::QF_TARGET_SRFS;
use sift_vec::cte_plan::lateral::is_fromless_row;
use sift_vec::cte_plan::lateral::is_function_rows;
use sift_vec::cte_plan::lateral::is_joined_rows;
use sift_vec::cte_plan::lateral::is_one_row_shape;
use sift_vec::cte_plan::lateral::is_plain_rows;
use sift_vec::cte_plan::lateral::is_raising_lookup_shape;
use sift_vec::cte_plan::lateral::mapping_subquery_shape_ok;
use sift_vec::cte_plan::left_engine::run_from_contains_rti;
use sift_vec::cte_plan::left_engine::run_grouped_barrier;
use sift_vec::cte_plan::left_engine::run_lat_join_after_uncond;
use sift_vec::cte_plan::left_engine::run_quals_ec_safe;
use sift_vec::cte_plan::left_spine::EC_ALLOW_EXPR_EQ;
use sift_vec::cte_plan::left_spine::EC_ALLOW_IS_NULL;
use sift_vec::cte_plan::left_spine::EC_ALLOW_NON_HASH_OP;
use sift_vec::cte_plan::left_spine::EC_KIND_CONST;
use sift_vec::cte_plan::left_spine::EC_KIND_NULLTEST;
use sift_vec::cte_plan::left_spine::EC_KIND_OPEXPR;
use sift_vec::cte_plan::left_spine::EC_LEVEL0_ONLY;
use sift_vec::cte_plan::left_spine::ECF_CONST_NULL;
use sift_vec::cte_plan::left_spine::ECF_CONST_TRUE;
use sift_vec::cte_plan::left_spine::ECF_HAS_LEVEL0;
use sift_vec::cte_plan::left_spine::ECF_KIND_BUILTIN;
use sift_vec::cte_plan::left_spine::ECF_KIND_HASHJOINABLE;
use sift_vec::cte_plan::left_spine::ECF_KIND_NARGS_2;
use sift_vec::cte_plan::left_spine::ECF_LHS_HAS_VAR;
use sift_vec::cte_plan::left_spine::ECF_LHS_IS_VAR;
use sift_vec::cte_plan::left_spine::ECF_LHS_PRESENT;
use sift_vec::cte_plan::left_spine::ECF_NT_IS_NULL;
use sift_vec::cte_plan::left_spine::SPINE_ACT_CONTINUE;
use sift_vec::cte_plan::left_spine::SPINE_ACT_HALT_FAIL;
use sift_vec::cte_plan::left_spine::SPINE_ACT_SERIES;
use sift_vec::cte_plan::left_spine::SPINE_ACT_TARGET_SERIES;
use sift_vec::cte_plan::left_spine::SPINE_PROOF_DISTINCT;
use sift_vec::cte_plan::left_spine::SPINE_PROOF_NONEMPTY;
use sift_vec::cte_plan::left_spine::const_pair_matches;
use sift_vec::cte_plan::left_spine::ec_conjunct_step;
use sift_vec::cte_plan::left_spine::lat_inner_subquery_ok;
use sift_vec::cte_plan::left_spine::lat_outer_query_ok;
use sift_vec::cte_plan::left_spine::spine_hop_query_step;
use sift_vec::cte_plan::pg::EX_ANDS_IMPLICIT;
use sift_vec::cte_plan::pg::EX_CONTAIN_LVL0;
use sift_vec::cte_plan::pg::EX_EQUAL;
use sift_vec::cte_plan::pg::EX_MAY_RAISE;
use sift_vec::cte_plan::pg::PG_EXPR;
use sift_vec::cte_plan::pg::PG_FIELDS;
use sift_vec::cte_plan::pg::PG_LIST;
use sift_vec::cte_plan::pg::PG_QUERY;
use sift_vec::cte_plan::pg::PG_TAG;
use sift_vec::cte_plan::pg::PgAstHost;
use sift_vec::cte_plan::pg::TAG_CONST;
use sift_vec::cte_plan::pg::TAG_FROM;
use sift_vec::cte_plan::pg::TAG_JOIN;
use sift_vec::cte_plan::pg::TAG_NULLTEST;
use sift_vec::cte_plan::pg::TAG_OP;
use sift_vec::cte_plan::pg::TAG_REF;
use sift_vec::cte_plan::pg::TAG_VAR;
use sift_vec::cte_plan::plan::affine_key_prepare;
use sift_vec::cte_plan::plan::compile_keys_finish;
use sift_vec::cte_plan::plan::join_path_finalize_costs;
use sift_vec::cte_plan::plan::join_path_group_counts;
use sift_vec::cte_plan::plan::native_agg_post_check;
use sift_vec::cte_plan::plan::scale_preagg_extra_total;
use sift_vec::cte_plan::plan::should_fuse_plan_paths;
use sift_vec::cte_plan::plan::xdim_key_is_map_key;
use sift_vec::cte_plan::read_walk::BEGIN_ABORTED;
use sift_vec::cte_plan::read_walk::BEGIN_CACHED;
use sift_vec::cte_plan::read_walk::BEGIN_RUN;
use sift_vec::cte_plan::read_walk::CteReadSession;
use sift_vec::cte_plan::read_walk::OWN_BRANCH_BARRIER;
use sift_vec::cte_plan::read_walk::OWN_BRANCH_ONLY_HOIST;
use sift_vec::cte_plan::read_walk::OWN_BRANCH_POSTAGG_MAT;
use sift_vec::cte_plan::read_walk::OWN_BRANCH_QUIET_OWN;
use sift_vec::cte_plan::read_walk::OWN_BRANCH_UNEXCUSED;
use sift_vec::cte_plan::read_walk::READER_QUIET;
use sift_vec::cte_plan::read_walk::READER_RAISES;
use sift_vec::cte_plan::read_walk::READER_RAISES_EXCUSED;
use sift_vec::cte_plan::read_walk::RT_LOCAL_UNCOND_W;
use sift_vec::cte_plan::read_walk::RT_UNCOND;
use sift_vec::cte_plan::read_walk::RT_UNCOND_W;
use sift_vec::cte_plan::read_walk::RT_WHOLE;
use sift_vec::cte_plan::read_walk_from::compute_q_flags;
use sift_vec::cte_plan::read_walk_from::lateral_rarg_subquery_step;
use sift_vec::cte_plan::read_walk_from::post_srf_reader_shape_ok;
use sift_vec::cte_plan::series::eval_series_cmp_multi;
use sift_vec::cte_plan::series::eval_series_int;
use sift_vec::cte_plan::series::eval_series_numeric_p1;
use sift_vec::cte_plan::series::eval_series_ts_p1;
use sift_vec::cte_plan::series::series_distinct_vals_ok;
use sift_vec::cte_plan::series::simple_values_query_ok;
use sift_vec::cte_plan::series::values_inspect_finish;

fn node4(kind: u32, jk: u32, flags: u32, rti: u32, ca: u32, cb: u32) -> [u32; 4] {
    [kind | (jk << 4) | (flags << 8), rti, ca, cb]
}

/// Pure-Rust mock [`PgAstHost`] exercising `left_engine` graph walkers end-to-end.
struct MockPgHost {
    tags: HashMap<u64, u64>,
    lists: RefCell<HashMap<u64, Vec<u64>>>,
    queries: HashMap<u64, [u64; 4]>,
    fields: HashMap<(u64, i32), [u64; 4]>,
    next_id: RefCell<u64>,
}

impl MockPgHost {
    fn new() -> Self {
        Self {
            tags: HashMap::new(),
            lists: RefCell::new(HashMap::new()),
            queries: HashMap::new(),
            fields: HashMap::new(),
            next_id: RefCell::new(1000),
        }
    }
}

impl PgAstHost for MockPgHost {
    type Error = ();

    fn pg(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], ()> {
        match op {
            PG_TAG => Ok([self.tags.get(&a).copied().unwrap_or(0), a, 0, 0]),
            PG_LIST => match c {
                -1 => Ok([
                    self.lists.borrow().get(&a).map_or(0, |v| v.len() as u64),
                    0,
                    0,
                    0,
                ]),
                -2 => {
                    let id = if a == 0 {
                        let mut n = self.next_id.borrow_mut();
                        *n += 1;
                        *n
                    } else {
                        a
                    };
                    self.lists.borrow_mut().entry(id).or_default().push(b);
                    Ok([id, 0, 0, 0])
                }
                i if i >= 0 => Ok([
                    self.lists
                        .borrow()
                        .get(&a)
                        .and_then(|v| v.get(i as usize))
                        .copied()
                        .unwrap_or(0),
                    0,
                    0,
                    0,
                ]),
                _ => Ok([0; 4]),
            },
            PG_QUERY => Ok(self.queries.get(&a).copied().unwrap_or([0; 4])),
            PG_FIELDS => Ok(self.fields.get(&(a, c)).copied().unwrap_or([0; 4])),
            PG_EXPR => match c {
                EX_ANDS_IMPLICIT => Ok([a, 0, 0, 0]),
                EX_CONTAIN_LVL0 => Ok([1, 0, 0, 0]),
                EX_MAY_RAISE => Ok([0, 0, 0, 0]),
                EX_EQUAL => Ok([u64::from(a == b), 0, 0, 0]),
                _ => Ok([0; 4]),
            },
            _ => Ok([0; 4]),
        }
    }

    fn ext(
        &self,
        _op: u32,
        _a: u64,
        _b: u64,
        _c: i32,
        _u: &[u64],
        _i: &[i32],
        _io: &mut [u8],
    ) -> Result<[u64; 4], ()> {
        Ok([0; 4])
    }
}

#[test]
fn left_engine_mock_host_walkers() {
    let mut h = MockPgHost::new();
    // FromExpr(10) -> [JoinExpr(20, LEFT, true_quals, Ref(30, rti=1), Ref(31, rti=2))]
    h.tags.insert(10, TAG_FROM);
    h.tags.insert(20, TAG_JOIN);
    h.tags.insert(30, TAG_REF);
    h.tags.insert(31, TAG_REF);
    h.lists.borrow_mut().insert(11, vec![20]);
    h.fields.insert((10, 1), [11, 0, 0, 0]);
    h.fields
        .insert((20, 2), [u64::from(JOIN_KIND_LEFT), 30, 31, 0]);
    h.fields.insert((30, 0), [1, 0, 0, 0]);
    h.fields.insert((31, 0), [2, 0, 0, 0]);

    assert!(run_from_contains_rti(&mut h, 10, 2).unwrap());
    assert!(!run_from_contains_rti(&mut h, 10, 9).unwrap());
    assert!(run_lat_join_after_uncond(&mut h, 10, 2, false).unwrap());

    // Grouped barrier query with hasAggs
    h.queries.insert(50, [QF_SELECT | QF_HAS_AGGS, 0, 0, 0]);
    assert!(run_grouped_barrier(&mut h, 50, &[], 0).unwrap());

    // EC-safe quals: [Const(true), NullTest(IS_NOT_NULL, Var(1,1)), OpExpr(Var(1,2) = Const(42))]
    h.tags.insert(60, TAG_CONST);
    h.fields.insert((60, 6), [0, 16, 1, 1]);
    h.tags.insert(61, TAG_NULLTEST);
    h.fields.insert((61, 8), [70, 1, 0, 0]);
    h.tags.insert(70, TAG_VAR);
    h.fields.insert((70, 5), [1, 1, 0, 0]);
    h.tags.insert(62, TAG_OP);
    h.lists.borrow_mut().insert(63, vec![71, 72]);
    h.fields.insert((62, 7), [63, 96, 1, 1]);
    h.tags.insert(71, TAG_VAR);
    h.fields.insert((71, 5), [1, 2, 0, 0]);
    h.tags.insert(72, TAG_CONST);
    h.fields.insert((72, 6), [0, 23, 42, 0]);
    h.lists.borrow_mut().insert(80, vec![60, 61, 62]);

    let (ok, seen) = run_quals_ec_safe(&mut h, 80, EC_LEVEL0_ONLY, 0).unwrap();
    assert!(ok);
    assert_eq!(h.lists.borrow().get(&seen).map(Vec::len), Some(1));
}
