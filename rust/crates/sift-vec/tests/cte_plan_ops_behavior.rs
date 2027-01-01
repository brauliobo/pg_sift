//! Behavior and edge-case tests for `sift_vec::cte_plan_ops` (safe Rust CTE
//! read/left/series engines, lateral inline/mapping/placement logic, and
//! top-level aggregate plan costing/validation).

use core::cell::RefCell;
use std::collections::HashMap;

use sift_plan_ir::query::records::{
    ConstHead, CteHead, FromHead, FuncHead, JoinAlias, JoinHead, NodeInfo, OpHead, QueryHead, QueryTail, RteHead,
    SetHead, TleHead, VarHead,
};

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
    queries: HashMap<u64, u64>,
    range_refs: HashMap<u64, i32>,
    froms: HashMap<u64, FromHead<u64>>,
    joins: HashMap<u64, JoinHead<u64>>,
    next_id: RefCell<u64>,
}

impl MockPgHost {
    fn new() -> Self {
        Self {
            tags: HashMap::new(),
            lists: RefCell::new(HashMap::new()),
            queries: HashMap::new(),
            range_refs: HashMap::new(),
            froms: HashMap::new(),
            joins: HashMap::new(),
            next_id: RefCell::new(1000),
        }
    }
}

impl sift_plan_ir::query::reader::ExprReader for MockPgHost {
    type Error = ();
    type Node = u64;
    fn node_info(&self, node: u64, _strip: bool) -> Result<NodeInfo<u64>, ()> {
        Ok(NodeInfo { tag: self.tags.get(&node).copied().unwrap_or(0), node })
    }
    fn len(&self, list: u64) -> Result<i32, ()> {
        Ok(self.lists.borrow().get(&list).map_or(0, |v| v.len() as i32))
    }
    fn nth(&self, list: u64, index: i32) -> Result<u64, ()> {
        Ok(self.lists.borrow().get(&list).and_then(|v| v.get(index as usize)).copied().unwrap_or(0))
    }
    fn target_fields(&self, _node: u64) -> Result<TleHead<u64>, ()> {
        Ok(Default::default())
    }
    fn var_fields(&self, _node: u64) -> Result<VarHead<u64>, ()> {
        Ok(Default::default())
    }
    fn const_fields(&self, _node: u64) -> Result<ConstHead, ()> {
        Ok(Default::default())
    }
    fn operator_fields(&self, _node: u64) -> Result<OpHead<u64>, ()> {
        Ok(Default::default())
    }
    fn function_fields(&self, _node: u64) -> Result<FuncHead<u64>, ()> {
        Ok(Default::default())
    }
}

impl sift_plan_ir::query::reader::NodeReader for MockPgHost {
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
    fn query_head(&self, q: u64) -> Result<QueryHead<u64>, ()> {
        let flags = self.queries.get(&q).copied().unwrap_or(0);
        Ok(QueryHead { flags, ..Default::default() })
    }
    fn range_ref(&self, node: u64) -> Result<i32, ()> {
        Ok(self.range_refs.get(&node).copied().unwrap_or(0))
    }
    fn from_fields(&self, node: u64) -> Result<FromHead<u64>, ()> {
        Ok(self.froms.get(&node).copied().unwrap_or_default())
    }
    fn join_fields(&self, node: u64) -> Result<JoinHead<u64>, ()> {
        Ok(self.joins.get(&node).copied().unwrap_or_default())
    }
    fn equal(&self, a: u64, b: u64) -> Result<bool, ()> {
        Ok(a == b)
    }
    fn ands_implicit(&self, node: u64) -> Result<u64, ()> {
        Ok(node)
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
    fn bitmap_overlap(&self, _a: u64, _b: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn free_bitmap(&self, _set: u64) -> Result<(), ()> {
        Ok(())
    }
    fn query_tail(&self, _q: u64) -> Result<QueryTail<u64>, ()> {
        Ok(Default::default())
    }
    fn rte_fields(&self, _rte: u64) -> Result<RteHead<u64>, ()> {
        Ok(Default::default())
    }
    fn cte_fields(&self, _cte: u64, _rte: u64) -> Result<CteHead<u64>, ()> {
        Ok(Default::default())
    }
    fn set_fields(&self, _node: u64) -> Result<SetHead<u64>, ()> {
        Ok(Default::default())
    }
    fn join_alias(&self, _node: u64) -> Result<JoinAlias, ()> {
        Ok(Default::default())
    }
    fn range_function(&self, _node: u64) -> Result<u64, ()> {
        Ok(0)
    }
    fn fold_constants(&self, _node: u64, _depth: i32) -> Result<Option<u64>, ()> {
        Ok(None)
    }
    fn pull_vars(&self, _node: u64) -> Result<u64, ()> {
        Ok(0)
    }
    fn pull_varnos(&self, _node: u64) -> Result<u64, ()> {
        Ok(0)
    }
    fn relids_jt(&self, _node: u64) -> Result<u64, ()> {
        Ok(0)
    }
    fn get_tle(&self, _targets: u64, _resno: u64) -> Result<u64, ()> {
        Ok(0)
    }
    fn volatile(&self, _node: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn replaces(&self, _node: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn outer_ref(&self, _node: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn may_raise(&self, _node: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn contain_var(&self, _node: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn unnullable(&self, _jointree: u64, _varno: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn qual_raise(&self, _node: u64, _query: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn expr_raise(&self, _node: u64, _query: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn sorts_raise(&self, _query: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn cte_raise(&self, _cte: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn has_sublink(&self, _node: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn nonstrict(&self, _node: u64) -> Result<bool, ()> {
        Ok(false)
    }
    fn vars_lvl(&self, _node: u64, _level: u64) -> Result<u64, ()> {
        Ok(0)
    }
    fn cte_inlined(&self, _cte: u64) -> Result<bool, ()> {
        Ok(false)
    }
}
impl PgAstHost for MockPgHost {
    type Error = ();
    type Node = u64;
    fn ast(&self) -> &impl sift_plan_ir::query::reader::NodeReader<Error = (), Node = u64> {
        self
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
    h.froms.insert(10, FromHead { list: 11, quals: 0 });
    h.joins.insert(20, JoinHead { kind: JOIN_KIND_LEFT as u8, larg: 30, rarg: 31, quals: 0 });
    h.range_refs.insert(30, 1);
    h.range_refs.insert(31, 2);

    assert!(run_from_contains_rti(&mut h, 10, 2).unwrap());
    assert!(!run_from_contains_rti(&mut h, 10, 9).unwrap());
    assert!(run_lat_join_after_uncond(&mut h, 10, 2, false).unwrap());

    // Grouped barrier query with hasAggs
    h.queries.insert(50, QF_SELECT | QF_HAS_AGGS);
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
