#![cfg(feature = "host-pg")]
use crate::ile::keys_src;
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::cte::leaf::{
    FD_PSTMT_RTABLE, FD_SCAN_RELID, NK_VAR, PG_RTE_RELATION, fd_get, node_tags, p_list_free,
    p_list_len, p_list_nth, p_list_nth_oid,
};
use crate::plan::cte::tree::{PlanWalkAct, WalkCtrl, stmt_walk};
use crate::plan::host::client;
use crate::plan::host::client::read;
use crate::plan::host::cte;
use crate::plan::host::cte::expressions;
use crate::plan::host::{inspect, pg};
use core::ffi::c_void;
use sift_host::SiftError;
use sift_plan_ir::cte::policy_driver::{CtePolicyHost, RelIndexLeads};
use sift_plan_ir::pg_ast::PgPtr;
use std::collections::HashSet;
impl CtePolicyHost for PgCteHost {
    fn rel_scannable(&mut self, relid: u32) -> Result<bool, SiftError> {
        keys_src::rel_scannable_impl(relid)
    }
    fn collect_agg_fact_oids(&mut self, stmt: PgPtr) -> Result<Vec<u32>, SiftError> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let rtable = client::fd_ptr(stmt.raw.cast(), FD_PSTMT_RTABLE);
        let rlen = p_list_len(rtable);
        stmt_walk(stmt.raw.cast(), &mut |p, _| {
            let (_, _, pk) = node_tags(p);
            if pk == 20 {
                let list =
                    cte::plan(&[0, (p) as usize as u64, 0, 0, 0, 0, 0, 0])?[0].cast::<c_void>();
                if !list.is_null() {
                    let n = p_list_len(list.cast());
                    for i in 0..n {
                        let oid = p_list_nth_oid(list.cast(), i);
                        if seen.insert(oid) {
                            out.push(oid);
                        }
                    }
                    p_list_free(list.cast());
                } else {
                    let srid = fd_get(p, FD_SCAN_RELID) as usize;
                    if srid > 0 && srid <= rlen && (expressions::scan_flags(p)? & 2) != 0 {
                        let rte = p_list_nth(rtable, srid - 1).cast::<c_void>();
                        if read::rte_kind(rte) == PG_RTE_RELATION {
                            let oid = read::rte_relid(rte) as u32;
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
        let rel =
            expressions::table_open(u64::from(relid), sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        let res = (|| -> Result<RelIndexLeads, SiftError> {
            let idxs = expressions::relation_indexes(rel)?;
            let n = p_list_len(idxs);
            let mut has_expr_index = false;
            let mut lead_attnos = Vec::new();
            for i in 0..n {
                let idxoid = p_list_nth_oid(idxs, i);
                let ir = expressions::index_open(u64::from(idxoid))?;
                let index = inspect::index_relation(ir.cast_const());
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
            Ok(RelIndexLeads {
                has_expr_index,
                lead_attnos,
            })
        })();
        let _ = pg::table_close(rel, sift_pg_base::pg::LockMode::NO_LOCK);
        res
    }
    fn collect_expr_vars(&mut self, expr: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        struct CollectVars<'a>(&'a mut Vec<PgPtr>);
        impl crate::plan::cte::tree_walk::WalkVisitor for CollectVars<'_> {
            #[inline(always)]
            fn visit(&mut self, n: u64) -> Result<WalkCtrl, SiftError> {
                if node_tags(n as usize as *mut sift_abi::PgNode).1 == NK_VAR {
                    self.0.push(pg_ptr(n));
                    return Ok(WalkCtrl::Skip);
                }
                Ok(WalkCtrl::Recurse)
            }
        }
        let mut vars = Vec::new();
        crate::plan::cte::tree_walk::deep_walk_with(
            expr.raw as usize as u64,
            None,
            0,
            false,
            CollectVars(&mut vars),
        )?;
        Ok(vars)
    }
}
