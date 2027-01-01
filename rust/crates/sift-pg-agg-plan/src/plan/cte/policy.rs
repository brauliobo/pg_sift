#![cfg(feature = "host-pg")]
use crate::ile::keys_src;
use crate::pg::{planner_node, planner_oids, required_node};
use crate::plan::bridge::query_tree::PlannerTree;
use crate::plan::cte::leaf::{NK_VAR, PG_RTE_RELATION, node_tags, p_list_free, p_list_len, p_list_nth};
use crate::plan::cte::tree::{PlanWalkAct, WalkCtrl, stmt_walk};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape;
use crate::plan::host::{inspect, pg};
use core::ffi::c_void;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_sys::pg as sys;
use sift_plan_ir::cte::policy_driver::{CtePolicyHost, RelIndexLeads};
use sift_plan_ir::pg_ast::PgVarInfo;
use std::collections::HashSet;
impl CtePolicyHost for PlannerTree<'_> {
    fn rel_scannable(&mut self, relid: u32) -> Result<bool, SiftError> {
        keys_src::rel_scannable_impl(relid)
    }
    fn collect_agg_fact_oids(&mut self, stmt: Self::Node) -> Result<Vec<u32>, SiftError> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let rtable = required_node::<sys::PlannedStmt>(&stmt.as_ptr())?.rtable().as_ptr().cast();
        let rlen = p_list_len(rtable);
        stmt_walk(stmt, &mut |plan, _| {
            let p = plan.as_ptr();
            let (_, _, pk) = node_tags(p);
            if pk == 20 {
                let list = shape::custom_scan_indexes(Some(plan))?.as_ptr().cast::<sift_abi::PgNode>().cast::<c_void>();
                if !list.is_null() {
                    for oid in planner_oids(&(list as *mut sift_abi::PgNode)).iter() {
                        if seen.insert(oid) {
                            out.push(oid);
                        }
                    }
                    p_list_free(list.cast());
                } else {
                    let srid = planner_node::<sys::Scan>(&p).map_or(0, |v| v.scanrelid() as usize);
                    if srid > 0 && srid <= rlen && (expressions::scan_flags(p)? & 2) != 0 {
                        let rte = p_list_nth(rtable, srid - 1).cast::<c_void>();
                        if read::rte_kind(planner_node(&rte.cast())) == PG_RTE_RELATION {
                            let oid = read::rte_relid(planner_node(&rte.cast())) as u32;
                            if seen.insert(oid) {
                                out.push(oid);
                            }
                        }
                    }
                }
            }
            Ok(PlanWalkAct::Continue)
        })?;
        Ok(out)
    }
    fn rel_competing_index_leads(&mut self, relid: u32) -> Result<RelIndexLeads, SiftError> {
        let rel = expressions::table_open(u64::from(relid), sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        let res = (|| -> Result<RelIndexLeads, SiftError> {
            let idxs = expressions::relation_indexes(rel)?;
            let mut has_expr_index = false;
            let mut lead_attnos = Vec::new();
            for idxoid in planner_oids(&(idxs as *mut sift_abi::PgNode)).iter() {
                let ir = expressions::index_open(u64::from(idxoid))?;
                let index = inspect::index_relation(unsafe { sift_pg_base::pg::planner::live(ir)? });
                pg::index_close(ir, sift_pg_base::pg::LockMode::NO_LOCK)?;
                if index.valid_lead {
                    let lead = index.first_key;
                    if lead == 0 {
                        has_expr_index = true;
                        break;
                    }
                    lead_attnos.push(lead);
                }
            }
            p_list_free(idxs);
            Ok(RelIndexLeads { has_expr_index, lead_attnos })
        })();
        let _ = pg::table_close(rel, sift_pg_base::pg::LockMode::NO_LOCK);
        res
    }
    fn collect_expr_vars(&mut self, expr: Self::Node) -> Result<Vec<PgVarInfo>, SiftError> {
        struct CollectVars<'a>(&'a mut Vec<PgVarInfo>);
        impl crate::plan::cte::tree_walk::WalkVisitor for CollectVars<'_> {
            #[inline(always)]
            fn visit(&mut self, n: crate::pg::NodeOpt<'_>) -> Result<WalkCtrl, SiftError> {
                if let Some(n) = n
                    && node_tags(n.as_ptr()).1 == NK_VAR
                {
                    self.0.push(crate::plan::bridge::pg_ast::var_snapshot(n));
                    return Ok(WalkCtrl::Skip);
                }
                Ok(WalkCtrl::Recurse)
            }
        }
        let mut vars = Vec::new();
        crate::plan::cte::tree_walk::deep_walk_with(expr.as_ptr(), None, 0, false, CollectVars(&mut vars))?;
        Ok(vars)
    }
}
