//! Safe Rust adapter for `sift-plan-ir::cte_policy_driver`, backed by
//! `pl_cte_leaf` and `pl_cte_tree` (zero C policy dispatcher).

#![cfg(feature = "host-pg")]

use std::collections::HashSet;

use sift_host::SiftError;
use sift_pg_base::abi::consts::ACCESS_SHARE_LOCK;
use sift_plan_ir::cte_policy_driver::{CtePolicyHost, RelIndexLeads};
use sift_plan_ir::pg_ast::PgPtr;

use crate::plan::bridge::pg_ast_host::PgCteHost;
use crate::plan::cte::leaf::{
    FD_PSTMT_RTABLE, FD_SCAN_RELID, NK_VAR, PG_RTE_RELATION, fd_get, leaf, node_tags, p_list_free,
    p_list_len, p_list_nth, p_list_nth_oid, pred, void_op,
};
use crate::plan::cte::tree::{PlanWalkAct, WalkCtrl, stmt_walk, walk_expr};
use crate::plan::host::client::read;

impl CtePolicyHost for PgCteHost {
    fn rel_scannable(&mut self, relid: u32) -> Result<bool, SiftError> {
        Ok((leaf(12, &[2, u64::from(relid), 0, 1])?[0] & 4) != 0)
    }

    fn collect_agg_fact_oids(&mut self, stmt: PgPtr) -> Result<Vec<u32>, SiftError> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let rtable = fd_get(stmt.0, FD_PSTMT_RTABLE);
        let rlen = p_list_len(rtable);
        stmt_walk(stmt.0, &mut |p, _| {
            let (_, _, pk) = node_tags(p);
            if pk == 20 {
                let list = leaf(13, &[0, p])?[0];
                if list != 0 {
                    let n = p_list_len(list);
                    for i in 0..n {
                        let oid = p_list_nth_oid(list, i);
                        if seen.insert(oid) {
                            out.push(oid);
                        }
                    }
                    p_list_free(list);
                } else {
                    let srid = fd_get(p, FD_SCAN_RELID) as usize;
                    if srid > 0 && srid <= rlen && (pred(61, p, 0, 0)? & 2) != 0 {
                        let rte = p_list_nth(rtable, srid - 1);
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
        let rel = pred(142, u64::from(relid), ACCESS_SHARE_LOCK as u64, 0)?;
        let res = (|| -> Result<RelIndexLeads, SiftError> {
            let idxs = pred(143, rel, 0, 0)?;
            let n = p_list_len(idxs);
            let mut has_expr_index = false;
            let mut lead_attnos = Vec::new();
            for i in 0..n {
                let idxoid = p_list_nth_oid(idxs, i);
                let ir = pred(144, u64::from(idxoid), 0, 0)?;
                let info = leaf(12, &[3, ir]);
                let _ = void_op(12, &[ir]);
                let info = info?;
                if info[0] != 0 {
                    let lead = info[1] as i64 as i16;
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
        let _ = void_op(11, &[rel]);
        res
    }

    fn collect_expr_vars(&mut self, expr: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let mut vars = Vec::new();
        walk_expr(expr.0, false, &mut |n| {
            if node_tags(n).1 == NK_VAR {
                vars.push(PgPtr(n));
                return Ok(WalkCtrl::Skip);
            }
            Ok(WalkCtrl::Recurse)
        })?;
        Ok(vars)
    }
}
