//! Behavior and edge-case tests for `sift_vec::cte_plan_ops` (safe Rust CTE
//! read/left/series engines, lateral inline/mapping/placement logic, and
//! top-level aggregate plan costing/validation).

use core::cell::RefCell;
use std::collections::HashMap;

use sift_vec::cte_plan::JOIN_KIND_LEFT;
use sift_vec::cte_plan::QF_HAS_AGGS;
use sift_vec::cte_plan::QF_SELECT;
use sift_vec::cte_plan::left_engine::run_from_contains_rti;
use sift_vec::cte_plan::left_engine::run_grouped_barrier;
use sift_vec::cte_plan::left_engine::run_lat_join_after_uncond;
use sift_vec::cte_plan::left_engine::run_quals_ec_safe;
use sift_vec::cte_plan::left_spine::EC_LEVEL0_ONLY;
use sift_vec::cte_plan::pg::PgAstHost;
use sift_vec::cte_plan::pg::TAG_FROM;
use sift_vec::cte_plan::pg::TAG_JOIN;
use sift_vec::cte_plan::pg::TAG_REF;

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

impl sift_vec::cte_plan::pg::CteRead for MockPgHost {
    type Error = ();
    fn node_info(&self, node: u64, _strip: bool) -> Result<[u64; 4], ()> {
        Ok([self.tags.get(&node).copied().unwrap_or(0), node, 0, 0])
    }
    fn len(&self, list: u64) -> Result<i32, ()> {
        Ok(self.lists.borrow().get(&list).map_or(0, |v| v.len() as i32))
    }
    fn nth(&self, list: u64, index: i32) -> Result<u64, ()> {
        Ok(self.lists.borrow().get(&list).and_then(|v| v.get(index as usize)).copied().unwrap_or(0))
    }
    fn append(&self, list: u64, node: u64) -> Result<u64, ()> {
        let id = if list == 0 {
            let mut n = self.next_id.borrow_mut();
            *n += 1;
            *n
        } else {
            list
        };
        self.lists.borrow_mut().entry(id).or_default().push(node);
        Ok(id)
    }
    fn free_list(&self, _list: u64) -> Result<(), ()> {
        Ok(())
    }
    fn bitmap_next(&self, _set: u64, _member: i32) -> Result<i32, ()> {
        Ok(0)
    }
    fn bitmap_has(&self, _set: u64, _member: i32) -> Result<bool, ()> {
        Ok(false)
    }
    fn bitmap_add(&self, _set: u64, _member: i32) -> Result<u64, ()> {
        Ok(0)
    }
    fn bitmap_overlap(&self, _a: u64, _b: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn free_bitmap(&self, _set: u64) -> Result<(), ()> {
        Ok(())
    }
    fn query_head(&self, q: u64) -> Result<[u64; 4], ()> {
        Ok(self.queries.get(&q).copied().unwrap_or([0; 4]))
    }
    fn query_tail(&self, q: u64) -> Result<[u64; 4], ()> {
        Ok(self.queries.get(&q).copied().unwrap_or([0; 4]))
    }
    fn rte_fields(&self, _rte: u64) -> Result<[u64; 4], ()> {
        Ok([0; 4])
    }
    fn cte_fields(&self, _a: u64, _b: u64) -> Result<[u64; 4], ()> {
        Ok([0; 4])
    }
    fn range_ref(&self, a: u64) -> Result<i32, ()> {
        Ok(self.fields.get(&(a, 0)).map_or(0, |v| v[0] as i32))
    }
    fn from_fields(&self, a: u64) -> Result<[u64; 4], ()> {
        Ok(self.fields.get(&(a, 1)).copied().unwrap_or([0; 4]))
    }
    fn join_fields(&self, a: u64) -> Result<[u64; 4], ()> {
        Ok(self.fields.get(&(a, 2)).copied().unwrap_or([0; 4]))
    }
    fn set_fields(&self, a: u64) -> Result<[u64; 4], ()> {
        Ok(self.fields.get(&(a, 3)).copied().unwrap_or([0; 4]))
    }
    fn target_fields(&self, a: u64) -> Result<[u64; 4], ()> {
        Ok(self.fields.get(&(a, 4)).copied().unwrap_or([0; 4]))
    }
    fn var_fields(&self, a: u64) -> Result<[u64; 4], ()> {
        Ok(self.fields.get(&(a, 5)).copied().unwrap_or([0; 4]))
    }
    fn const_fields(&self, a: u64) -> Result<[u64; 4], ()> {
        Ok(self.fields.get(&(a, 6)).copied().unwrap_or([0; 4]))
    }
    fn operator_fields(&self, a: u64) -> Result<[u64; 4], ()> {
        Ok(self.fields.get(&(a, 7)).copied().unwrap_or([0; 4]))
    }
    fn null_fields(&self, a: u64) -> Result<[u64; 4], ()> {
        Ok(self.fields.get(&(a, 8)).copied().unwrap_or([0; 4]))
    }
    fn function_fields(&self, a: u64) -> Result<[u64; 4], ()> {
        Ok(self.fields.get(&(a, 9)).copied().unwrap_or([0; 4]))
    }
    fn join_alias(&self, a: u64) -> Result<[u64; 4], ()> {
        Ok(self.fields.get(&(a, 2)).copied().unwrap_or([0; 4]))
    }
    fn range_function(&self, a: u64) -> Result<u64, ()> {
        Ok(self.fields.get(&(a, 9)).map_or(0, |v| v[0]))
    }
    fn fold_constants(&self, _node: u64, _depth: i32) -> Result<[u64; 4], ()> {
        Ok([0; 4])
    }
    fn equal(&self, a: u64, b: u64) -> Result<bool, ()> {
        Ok(a == b)
    }
    fn ands_implicit(&self, a: u64) -> Result<u64, ()> {
        Ok(a)
    }
    fn pull_vars(&self, _a: u64) -> Result<u64, ()> {
        Ok(0)
    }
    fn pull_varnos(&self, _a: u64) -> Result<u64, ()> {
        Ok(0)
    }
    fn relids_jt(&self, _a: u64) -> Result<u64, ()> {
        Ok(0)
    }
    fn get_tle(&self, _a: u64, _b: u64) -> Result<u64, ()> {
        Ok(0)
    }
    fn volatile(&self, _a: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn replaces(&self, _a: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn outer_ref(&self, _a: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn may_raise(&self, _a: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn contain_var(&self, _a: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn contain_lvl0(&self, _a: u64) -> Result<bool, ()> {
        Ok(true)
    }
    fn unnullable(&self, _a: u64, _b: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn qual_raise(&self, _a: u64, _b: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn expr_raise(&self, _a: u64, _b: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn sorts_raise(&self, _a: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn cte_raise(&self, _a: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn has_sublink(&self, _a: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn nonstrict(&self, _a: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn vars_lvl(&self, _a: u64, _b: u64) -> Result<u64, ()> {
        Ok(0)
    }
    fn cte_inlined(&self, _a: u64) -> Result<bool, ()> {
        Ok(false)
    }
}
impl PgAstHost for MockPgHost {
    type Error = ();
    fn ast(&self) -> &impl sift_vec::cte_plan::pg::CteRead<Error = ()> {
        self
    }
    fn ext(&self, _op: u32, _a: u64, _b: u64, _c: i32, _u: &[u64], _i: &[i32], _io: &mut [u8]) -> Result<[u64; 4], ()> {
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
    h.fields.insert((20, 2), [u64::from(JOIN_KIND_LEFT), 30, 31, 0]);
    h.fields.insert((30, 0), [1, 0, 0, 0]);
    h.fields.insert((31, 0), [2, 0, 0, 0]);

    assert!(run_from_contains_rti(&mut h, 10, 2).unwrap());
    assert!(!run_from_contains_rti(&mut h, 10, 9).unwrap());
    assert!(run_lat_join_after_uncond(&mut h, 10, 2, false).unwrap());

    // Grouped barrier query with hasAggs
    h.queries.insert(50, [QF_SELECT | QF_HAS_AGGS, 0, 0, 0]);
    assert!(run_grouped_barrier(&mut h, 50, &[], 0).unwrap());
}
#[test]
fn ec_quals_keep_typed_operands_and_reject_duplicate_keys() {
    use sift_vec::cte_plan::left_lat_engine::EcClause;
    let columns = [1, 2];
    let eq = EcClause::Operator {
        level_zero: true,
        builtin: true,
        hashable: true,
        raises: false,
        lhs: &columns[1],
        null_constant: false,
    };
    let clauses = [
        EcClause::Constant { null: false, truth: true },
        EcClause::NullTest { level_zero: true, not_null: true, is_null: false, row: false, arg: &columns[0] },
        eq,
    ];
    let mut seen = Vec::new();
    for expected in [true, false] {
        let result = run_quals_ec_safe(
            clauses.iter().copied().map(Ok::<_, ()>),
            EC_LEVEL0_ONLY,
            &mut seen,
            |att| Ok(Some((0, *att))),
            |_| Ok(false),
            |a, b| Ok(a == b),
        )
        .unwrap();
        assert_eq!(result, expected);
        assert_eq!(seen, [&columns[1]]);
    }
}

#[test]
fn reader_cache_distinguishes_borrowed_ancestors_and_column_sets() {
    use sift_vec::cte_plan::read_walk::{BEGIN_CACHED, BEGIN_RUN, BeginLevelArgs, CteReadSession};

    let mut session = CteReadSession::new(4, 8, 1, &[], 0);
    let mut visit = |stack: &[Option<&'static str>], cols: &[i32]| {
        let (status, _) = session.begin_level(BeginLevelArgs {
            q_id: Some("reader"),
            stack,
            guaranteed_all: false,
            guaranteed_cols: cols,
            possible_all: true,
            possible_cols: &[],
            whole: true,
            uncond: false,
        });
        if status == BEGIN_RUN {
            session.finish_frame(false, &[], false);
        }
        status
    };
    let parents = [Some("outer"), Some("root")];
    assert_eq!(visit(&parents, &[1]), BEGIN_RUN);
    assert_eq!(visit(&parents, &[1]), BEGIN_CACHED);
    assert_eq!(visit(&[Some("root"), Some("outer")], &[1]), BEGIN_RUN);
    assert_eq!(visit(&[None, Some("root")], &[1]), BEGIN_RUN);
    assert_eq!(visit(&parents, &[2]), BEGIN_RUN);
    assert_eq!(visit(&parents, &[1]), BEGIN_CACHED);
    assert_eq!(session.steps, 4);
}
