#![cfg(feature = "host-pg")]
use crate::pg::{NodeOpt, opt_abi};
use crate::plan::bridge::pg_ast::{PgCteHost, pg_contain_volatile, pg_list_from};
use crate::plan::cte::engines::{
    run_series_nonempty_direct, run_target_series_nonempty_direct, run_values_query_quiet_direct,
};
use crate::plan::cte::leaf::{
    PG_SL_ANY, ScanOriginRs, cstr_string, join_origins_new, p_list_free, with_cstr, with_join_origins,
    with_join_origins_mut,
};
use crate::plan::cte::tree::body_may_raise;
use crate::plan::fields::{child, field, set_fields, typed};
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use core::ffi::c_void;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as sys;
use sift_plan_ir::cte::join_pin_driver::{
    CteJoinPinHost, PinOriginSnap, PinRteAliasInfo, PinSublinkInfo, parse_scan_origin_id,
};
use sift_plan_ir::cte::props_driver::run_series_query_safe;

impl<'pg> CteJoinPinHost for PgCteHost<'pg> {
    fn set_query_id(&mut self, q: NodeOpt<'pg>, qid: i64) -> Result<(), SiftError> {
        set_fields!(q.as_ptr(), Query, queryId = (qid) as _);
        Ok(())
    }
    fn body_raises_non_union(&mut self, q: NodeOpt<'pg>, ancestors: &[NodeOpt<'pg>]) -> Result<bool, SiftError> {
        let anc_list = pg_list_from(ancestors.iter().copied())?;
        let resolved = crate::plan::cte::engines::resolve_values_rtes_rs(q, anc_list)?;
        let raises = body_may_raise(resolved)?
            && !run_values_query_quiet_direct(q, ancestors)?
            && !run_series_query_safe(self, q, anc_list)?;
        p_list_free(anc_list.as_ptr().cast());
        Ok(raises)
    }
    fn union_shell_raises(&mut self, q: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let shell_copy = expressions::shallow_query(q)?;
        let shell = shell_copy.as_ptr();
        set_fields!(shell, Query, rtable = core::ptr::null_mut());
        let r = checks::query_raises(Some(shell_copy))? != 0;
        pg::free(shell)?;
        Ok(r)
    }
    fn body_exact_bounded(
        &mut self,
        top: NodeOpt<'pg>,
        parents_top: &[NodeOpt<'pg>],
        cte: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        let stk = pg_list_from(parents_top.iter().copied())?;
        let ok = checks::exact_bounded(top, stk, cte)? != 0;
        p_list_free(stk.as_ptr().cast());
        Ok(ok)
    }
    fn series_nonempty(&mut self, body: NodeOpt<'pg>, outer: &[NodeOpt<'pg>]) -> Result<bool, SiftError> {
        if run_target_series_nonempty_direct(body, outer)? {
            return Ok(true);
        }
        run_series_nonempty_direct(self, body, outer)
    }
    fn origins_find_or_add_cte(&mut self, origins: NodeOpt<'pg>, cte: NodeOpt<'pg>) -> Result<(i32, bool), SiftError> {
        Ok(with_join_origins_mut(origins, |o| {
            if let Some(pos) = o.ctes.iter().position(|&c| c == cte) {
                return ((pos + 1) as i32, true);
            }
            o.ctes.push(cte);
            (o.ctes.len() as i32, false)
        })
        .unwrap_or((0, false)))
    }
    fn origins_mark_cte_flag(&mut self, origins: NodeOpt<'pg>, id: i32, raising: bool) -> Result<(), SiftError> {
        let _ = with_join_origins_mut(origins, |o| {
            if raising {
                o.raising_ctes.insert(id);
            } else {
                o.nonempty_quiet_ctes.insert(id);
            }
        });
        Ok(())
    }
    fn origins_add_scan(
        &mut self,
        origins: NodeOpt<'pg>,
        rte: NodeOpt<'pg>,
        cte: NodeOpt<'pg>,
        cte_id: i32,
    ) -> Result<i32, SiftError> {
        let orig_alias = child!(rte, RangeTblEntry, alias);
        Ok(with_join_origins_mut(origins, |o| {
            let id = o.scans.len() as i32;
            o.scans.push(ScanOriginRs { cte_id, rte, cte, orig_alias });
            id
        })
        .unwrap_or_default())
    }
    fn origins_reserve_query(&mut self, origins: NodeOpt<'pg>) -> Result<i32, SiftError> {
        Ok(with_join_origins_mut(origins, |o| {
            let id = o.queries.len() as i32;
            o.queries.push(Vec::new());
            id
        })
        .unwrap_or(0))
    }
    fn origins_set_query_scans(
        &mut self,
        origins: NodeOpt<'pg>,
        id: i32,
        scans: Vec<PinOriginSnap<NodeOpt<'pg>>>,
    ) -> Result<(), SiftError> {
        let _ = with_join_origins_mut(origins, |o| {
            if let Some(slot) = o.queries.get_mut(id as usize) {
                *slot = scans;
            }
        });
        Ok(())
    }
    fn origins_query_scans(&self, origins: NodeOpt<'pg>, qid: i32) -> Vec<PinOriginSnap<NodeOpt<'pg>>> {
        with_join_origins(origins, |o| o.queries.get(qid as usize).cloned()).flatten().unwrap_or_default()
    }
    fn origins_mark_quiet_lookup(&mut self, origins: NodeOpt<'pg>, id: i32) -> Result<(), SiftError> {
        let _ = with_join_origins_mut(origins, |o| {
            o.quiet_lookups.insert(id);
        });
        Ok(())
    }
    fn sublink_info(&self, sl: NodeOpt<'pg>) -> PinSublinkInfo<NodeOpt<'pg>> {
        if sl.is_none() {
            return PinSublinkInfo::default();
        }
        let link = typed::<sys::SubLink>(sl);
        PinSublinkInfo {
            is_any: link.map_or(0, |v| v.sub_link_type().0 as u64) == PG_SL_ANY,
            subselect: opt_abi(link.and_then(|v| v.subselect())),
            testexpr: opt_abi(link.and_then(|v| v.testexpr())),
        }
    }
    fn collect_sublinks(&mut self, node: NodeOpt<'pg>, is_query: bool) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        checks::sublinks(node, u64::from(is_query))
    }
    fn sublink_is_quiet_lookup(&mut self, sl: NodeOpt<'pg>, stack: &[NodeOpt<'pg>]) -> Result<bool, SiftError> {
        let sub = child!(sl, SubLink, subselect);
        if checks::outer_vars(sub, 0)? != 0 || pg_contain_volatile(sl)? {
            return Ok(false);
        }
        let stk = pg_list_from(stack.iter().copied())?;
        let raises = checks::body_raises(stk, Default::default(), sl, Default::default(), 0)? != 0;
        p_list_free(stk.as_ptr().cast());
        Ok(!raises)
    }
    fn rte_alias_info(&self, rte: NodeOpt<'pg>) -> PinRteAliasInfo<NodeOpt<'pg>> {
        let entry = typed::<sys::RangeTblEntry>(rte);
        let alias = opt_abi(entry.and_then(|v| v.alias()));
        let eref = opt_abi(entry.and_then(|v| v.eref()));
        PinRteAliasInfo {
            alias_ptr: alias,
            alias_name: cstr_string(super::leaf::node_name(alias)),
            eref_aliasname: cstr_string(super::leaf::node_name(eref)),
        }
    }
    fn set_rte_origin_tag(&mut self, rte: NodeOpt<'pg>, name: &str) -> Result<(), SiftError> {
        let old = child!(rte, RangeTblEntry, alias);
        let colnames = old.and_then(|alias| child!(Some(alias), Alias, colnames));
        let al = with_cstr(name, |s| expressions::make_alias(s, colnames))?.as_ptr();
        set_fields!(rte.as_ptr(), RangeTblEntry, alias = al.cast());
        Ok(())
    }
    fn restore_rte_from_origin(
        &mut self,
        rte: NodeOpt<'pg>,
        origins: NodeOpt<'pg>,
        scan_id: i32,
    ) -> Result<(), SiftError> {
        let alias = with_join_origins(origins, |o| o.scans.get(scan_id as usize).map(|s| s.orig_alias));
        if let Some(alias) = alias.flatten() {
            let cp = expressions::copy_node(alias)?.as_ptr().cast::<c_void>();
            set_fields!(rte.as_ptr(), RangeTblEntry, alias = cp.cast());
        }
        Ok(())
    }
    fn query_id(&self, q: NodeOpt<'pg>) -> i64 {
        field!(q, Query, query_id) as i64
    }
    fn stmt_rtable(&self, stmt: NodeOpt<'pg>) -> NodeOpt<'pg> {
        child!(stmt, PlannedStmt, rtable)
    }
    fn alloc_origins(&mut self) -> Result<NodeOpt<'pg>, SiftError> {
        join_origins_new()
    }
}
pub fn scan_origin_id_rs(rte: Option<PgRef<'_, sift_pg_sys::pg::RangeTblEntry>>) -> i32 {
    let Some(nm) = rte.and_then(|r| r.alias()).and_then(|a| a.aliasname()).and_then(|s| s.to_str().ok()) else {
        return -1;
    };
    parse_scan_origin_id(nm)
}

use sift_pg_base::pg::borrow::PgRefOpt;
