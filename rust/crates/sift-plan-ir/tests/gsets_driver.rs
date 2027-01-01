use sift_plan_ir::cte::policy_driver::{CtePolicyHost, RelIndexLeads, run_fact_has_competing_index};
use sift_plan_ir::gsets_driver::{GsetHost, GsetHostExpr, run_plain_grouping_sets, run_prune_grouping_sets};
use sift_plan_ir::gsets_prune::GsetTargetIr;
use sift_plan_ir::pg_ast::{
    PG_NODE_FROM_EXPR, PG_NODE_QUERY, PG_Q_HAS_GSETS, PG_Q_SELECT, PG_RTE_RELATION, PG_RTE_SUBQUERY, PgCteInfo,
    PgJoinInfo, PgQueryInfo, PgRteInfo, PgVarInfo, QueryTree,
};

#[derive(Default)]
struct Arena {
    queries: Vec<PgQueryInfo<Option<usize>, usize>>,
    lists: Vec<Vec<usize>>,
    rtes: Vec<PgRteInfo<Option<usize>, usize>>,
    vars: Vec<PgVarInfo>,
    joins: Vec<PgJoinInfo<Option<usize>>>,
}

impl QueryTree for Arena {
    type Error = &'static str;
    type Node = usize;
    type List = usize;
    type Cells = std::vec::IntoIter<Option<usize>>;
    const NIL: usize = 0;
    fn check_stack_and_int(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    fn query_info(&self, q: usize) -> PgQueryInfo<Option<usize>, usize> {
        self.queries[q]
    }
    fn sgc_ref(&self, n: usize) -> u32 {
        n as u32
    }
    fn wc_partition(&self, wc: usize) -> usize {
        wc
    }
    fn contain_volatile(&mut self, _: usize) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn cells(&self, list: usize) -> Self::Cells {
        self.lists[list].iter().copied().map(Some).collect::<Vec<_>>().into_iter()
    }
    fn rte_info(&self, n: usize) -> PgRteInfo<Option<usize>, usize> {
        self.rtes[n].clone()
    }
    fn cte_info(&self, n: usize) -> PgCteInfo<Option<usize>> {
        PgCteInfo { ctequery: Some(n), ..Default::default() }
    }
    fn node_kind(&self, _: usize) -> u8 {
        PG_NODE_QUERY
    }
    fn join_info(&self, n: usize) -> PgJoinInfo<Option<usize>> {
        self.joins[n]
    }
    fn list_get(&self, list: usize, index: usize) -> Option<usize> {
        self.lists[list].get(index).copied()
    }
    fn from_items(&self, root: usize) -> usize {
        self.joins[root].a.unwrap_or(Self::NIL)
    }
    fn collect_sublink_queries(&mut self, _: usize) -> Result<Vec<usize>, Self::Error> {
        Ok(Vec::new())
    }
}

impl GsetHost for Arena {
    fn expanded_sets(&self, sets: usize) -> Vec<Vec<u32>> {
        self.lists[sets].iter().map(|&set| self.lists[set].iter().map(|&id| id as u32).collect()).collect()
    }
    fn query_props(&mut self, _: usize, _: bool, _: bool) -> Result<(bool, bool, bool), Self::Error> {
        unreachable!()
    }
    fn expr_step(&mut self, _: usize) -> Result<GsetHostExpr<usize, usize>, Self::Error> {
        unreachable!()
    }
    fn target_info(&mut self, _: usize, _: usize, _: bool, _: bool) -> Result<GsetTargetIr, Self::Error> {
        unreachable!()
    }
    fn window_plain_var(&mut self, _: usize, _: usize) -> Result<(u32, i16), Self::Error> {
        unreachable!()
    }
    fn asks_grouping(&mut self, _: usize) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn expand_sets(&mut self, q: usize, _: i32) -> Result<usize, Self::Error> {
        Ok(self.queries[q].gclause + 1)
    }
    fn clear_plain_gsets(&mut self, q: usize) -> Result<(), Self::Error> {
        self.queries[q].flags &= !PG_Q_HAS_GSETS;
        Ok(())
    }
    fn apply_kept_sets(&mut self, _: usize, _: usize, _: &[u32]) -> Result<(), Self::Error> {
        unreachable!()
    }
}

#[test]
fn simplify_children_preserves_the_empty_grouping_set() {
    let mut tree = Arena {
        queries: vec![
            PgQueryInfo { flags: PG_Q_SELECT, rtable: 1, ctes: 2, ..Default::default() },
            PgQueryInfo { flags: PG_Q_SELECT | PG_Q_HAS_GSETS, gclause: 3, ..Default::default() },
            PgQueryInfo { flags: PG_Q_SELECT | PG_Q_HAS_GSETS, gclause: 5, ..Default::default() },
        ],
        lists: vec![vec![], vec![0], vec![2], vec![7, 8], vec![3], vec![9], vec![0]],
        rtes: vec![PgRteInfo { kind: PG_RTE_SUBQUERY, subquery: Some(1), ..Default::default() }],
        ..Default::default()
    };
    run_plain_grouping_sets(&mut tree, Some(0)).unwrap();
    assert_eq!(tree.queries[1].flags, PG_Q_SELECT);
    assert_eq!(tree.queries[2].flags, PG_Q_SELECT | PG_Q_HAS_GSETS);
    assert!(!run_prune_grouping_sets(&mut tree, None).unwrap());
}

impl CtePolicyHost for Arena {
    fn rel_scannable(&mut self, _: u32) -> Result<bool, Self::Error> {
        Ok(true)
    }
    fn collect_agg_fact_oids(&mut self, stmt: usize) -> Result<Vec<u32>, Self::Error> {
        Ok(vec![self.rtes[stmt].relid])
    }
    fn rel_competing_index_leads(&mut self, _: u32) -> Result<RelIndexLeads, Self::Error> {
        Ok(RelIndexLeads { has_expr_index: false, lead_attnos: vec![3] })
    }
    fn collect_expr_vars(&mut self, expr: usize) -> Result<Vec<PgVarInfo>, Self::Error> {
        Ok(vec![self.vars[expr]])
    }
}

#[test]
fn competing_index_matches_the_fact_and_leading_column() {
    let mut tree = Arena {
        queries: vec![PgQueryInfo { rtable: 1, jointree: Some(0), ..Default::default() }],
        lists: vec![vec![], vec![1, 0]],
        rtes: [20, 30].map(|relid| PgRteInfo { kind: PG_RTE_RELATION, relid, ..Default::default() }).into(),
        joins: vec![PgJoinInfo { kind: PG_NODE_FROM_EXPR, quals: Some(0), ..Default::default() }],
        vars: vec![PgVarInfo::default()],
    };
    for (varno, varattno, expected) in [(2, 3, true), (2, 2, false), (1, 3, false), (0, 3, false), (3, 3, false)] {
        tree.vars[0] = PgVarInfo { varno, varattno, ..Default::default() };
        assert_eq!(run_fact_has_competing_index(&mut tree, 0, Some(0)).unwrap(), expected);
    }
}

use sift_plan_ir::cte::window_driver::{CteWindowHost, WinTleInfo, run_window_subquery_props};
use sift_plan_ir::pg_ast::{PG_NODE_RANGE_TBL_REF, PG_Q_HAS_WINDOW, RT_LOCAL_UNCOND_W, RT_UNCOND};

impl CteWindowHost for Arena {
    fn has_outer_ref(&mut self, _: usize) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn planner_replaces(&mut self, _: usize) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn replaces_targets(&mut self, _: usize) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn tle_by_resno(&self, list: usize, resno: i16) -> Option<WinTleInfo<usize>> {
        let expr = self.list_get(list, usize::try_from(resno - 1).ok()?)?;
        Some(WinTleInfo { resjunk: false, ressortgroupref: expr as u32, expr })
    }
    fn sgc_expr(&mut self, sgc: usize, _: usize) -> Result<Option<usize>, Self::Error> {
        Ok(Some(sgc))
    }
    fn equal(&mut self, a: usize, b: usize) -> Result<bool, Self::Error> {
        Ok(a == b)
    }
    fn pull_vars(&mut self, n: usize) -> Result<Vec<PgVarInfo>, Self::Error> {
        Ok(vec![self.vars[n]])
    }
    fn quals_ec_safe(&mut self, _: Option<usize>, _: u8) -> Result<bool, Self::Error> {
        Ok(true)
    }
    fn and_clauses(&mut self, quals: Option<usize>) -> Result<usize, Self::Error> {
        Ok(quals.unwrap_or(Self::NIL))
    }
    fn contain_window_func(&mut self, _: usize) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn cte_inlined(&mut self, _: usize) -> Result<bool, Self::Error> {
        Ok(true)
    }
    fn folded_query_cached(&mut self, _: Option<usize>, q: usize) -> Result<Option<usize>, Self::Error> {
        Ok(Some(q))
    }
}

#[test]
fn window_filter_distinguishes_partition_keys_from_other_columns() {
    let mut tree = Arena {
        queries: vec![
            PgQueryInfo { jointree: Some(0), rtable: 2, ..Default::default() },
            PgQueryInfo { flags: PG_Q_SELECT | PG_Q_HAS_WINDOW, tlist: 3, wclause: 4, ..Default::default() },
        ],
        lists: vec![vec![], vec![1], vec![0], vec![7, 8], vec![5], vec![7]],
        rtes: vec![PgRteInfo { kind: PG_RTE_SUBQUERY, subquery: Some(1), ..Default::default() }],
        vars: vec![PgVarInfo { varno: 1, ..Default::default() }],
        joins: vec![
            PgJoinInfo { kind: PG_NODE_FROM_EXPR, a: Some(1), quals: Some(2), ..Default::default() },
            PgJoinInfo { kind: PG_NODE_RANGE_TBL_REF, rti: 1, ..Default::default() },
        ],
    };
    for (col, flag) in [(1, 0), (2, RT_UNCOND | RT_LOCAL_UNCOND_W), (3, 0)] {
        tree.vars[0].varattno = col;
        let result = run_window_subquery_props(&mut tree, 0, 0, &[0], false, 1, None, false).unwrap();
        assert_eq!((result.matched, result.rt_flag & (RT_UNCOND | RT_LOCAL_UNCOND_W)), (flag != 0, flag));
    }
}
