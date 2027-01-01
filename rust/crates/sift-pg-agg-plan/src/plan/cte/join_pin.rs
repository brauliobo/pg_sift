#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::ir::ptr_u;
use crate::plan::bridge::pg_ast::{NodePtr, PgCteHost, pg_contain_volatile, pg_list_from};
use crate::plan::cte::engines::{
    run_series_nonempty_direct, run_target_series_nonempty_direct, run_values_query_quiet_direct,
};
use crate::plan::cte::leaf::{
    FD_ALIAS_COLNAMES, FD_ALIAS_NAME, FD_PSTMT_RTABLE, FD_Q_QUERY_ID, FD_Q_RTABLE, FD_RTE_ALIAS, FD_SL_SUBSELECT,
    FD_SL_TESTEXPR, FD_SL_TYPE, PG_SL_ANY, ScanOriginRs, cstr_string, fd_ptr, fd_set, join_origins_new, p_list_free,
    p_list_slice, with_cstr, with_join_origins, with_join_origins_mut,
};
use crate::plan::cte::tree::body_may_raise;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, pg};
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_plan_ir::cte::join_pin_driver::{
    CteJoinPinHost, PinOriginSnap, PinRteAliasInfo, PinSublinkInfo, parse_scan_origin_id,
};
use sift_plan_ir::cte::props_driver::run_series_query_safe;

impl<'pg> CteJoinPinHost for PgCteHost<'pg> {
    fn set_query_id(&mut self, q: NodeOpt<'pg>, qid: i64) -> Result<(), SiftError> {
        client::fd_set(q.cast(), FD_Q_QUERY_ID, qid as u64);
        Ok(())
    }
    fn body_raises_non_union(&mut self, q: NodeOpt<'pg>, ancestors: &[NodeOpt<'pg>]) -> Result<bool, SiftError> {
        let anc_list = pg_list_from(ancestors.iter().copied())?;
        let resolved = crate::plan::cte::engines::resolve_values_rtes_rs(q, anc_list)?;
        let raises = body_may_raise(resolved)?
            && !run_values_query_quiet_direct(
                (q.node()) as usize as u64,
                crate::plan::host::client::ptr_list_slice(anc_list.cast()),
            )?
            && !run_series_query_safe(self, q, anc_list)?;
        p_list_free(anc_list.cast());
        Ok(raises)
    }
    fn union_shell_raises(&mut self, q: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let shell = expressions::alloc_zero(q_sz)?;
        expressions::copy_bytes(shell, q.cast(), q_sz)?;
        fd_set(shell, FD_Q_RTABLE, 0);
        let r = checks::query_raises(unsafe { borrow_node(shell) })? != 0;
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
        p_list_free(stk.cast());
        Ok(ok)
    }
    fn series_nonempty(&mut self, body: NodeOpt<'pg>, outer: &[NodeOpt<'pg>]) -> Result<bool, SiftError> {
        let raw: Vec<u64> = outer.iter().copied().map(ptr_u).collect();
        if run_target_series_nonempty_direct((body.node()) as usize as u64, &raw)? {
            return Ok(true);
        }
        run_series_nonempty_direct(self, body, &raw)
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
        let orig_alias = super::leaf::child(rte, FD_RTE_ALIAS);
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
        PinSublinkInfo {
            is_any: client::fd_get(sl.cast(), FD_SL_TYPE) == PG_SL_ANY,
            subselect: super::leaf::child(sl, FD_SL_SUBSELECT),
            testexpr: super::leaf::child(sl, FD_SL_TESTEXPR),
        }
    }
    fn collect_sublinks(&mut self, node: NodeOpt<'pg>, is_query: bool) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let lp = checks::sublinks(node, u64::from(is_query))?;
        Ok(p_list_slice(lp).iter().copied().map(|p| unsafe { borrow_node(p) }).collect())
    }
    fn sublink_is_quiet_lookup(&mut self, sl: NodeOpt<'pg>, stack: &[NodeOpt<'pg>]) -> Result<bool, SiftError> {
        let sub = client::fd_ptr(sl.cast(), FD_SL_SUBSELECT);
        if checks::outer_vars(sub, 0)? != 0 || pg_contain_volatile(sl)? {
            return Ok(false);
        }
        let stk = pg_list_from(stack.iter().copied())?.node();
        let raises =
            checks::body_raises(unsafe { borrow_node(stk) }, Default::default(), sl, Default::default(), 0)? != 0;
        p_list_free(stk.cast());
        Ok(!raises)
    }
    fn rte_alias_info(&self, rte: NodeOpt<'pg>) -> PinRteAliasInfo<NodeOpt<'pg>> {
        let rp = rte.cast::<c_void>();
        let alias = client::read::rte_alias(rp).cast::<PgNode>();
        let eref = client::read::rte_eref(rp);
        PinRteAliasInfo {
            alias_ptr: unsafe { borrow_node(alias) },
            alias_name: if !alias.is_null() {
                // SAFETY: `FD_ALIAS_NAME` is null or a live NUL-terminated alias string.
                cstr_string(unsafe { PgRef::from_raw(fd_ptr(alias, FD_ALIAS_NAME).cast()) })
            } else {
                String::new()
            },
            eref_aliasname: if !eref.is_null() {
                // SAFETY: `FD_ALIAS_NAME` is null or a live NUL-terminated alias string.
                cstr_string(unsafe { PgRef::from_raw(fd_ptr(eref.cast(), FD_ALIAS_NAME).cast()) })
            } else {
                String::new()
            },
        }
    }
    fn set_rte_origin_tag(&mut self, rte: NodeOpt<'pg>, name: &str) -> Result<(), SiftError> {
        let old = client::fd_ptr(rte.cast(), FD_RTE_ALIAS);
        let colnames =
            if !old.is_null() { fd_ptr(old, FD_ALIAS_COLNAMES).cast::<PgNode>() } else { ptr::null_mut::<PgNode>() };
        let al = with_cstr(name, |s| {
            expressions::make_alias(unsafe { borrow_node(s) }, unsafe { borrow_node(colnames) })
                .map(|p: NodeOpt<'_>| p.cast::<c_void>())
        })?;
        client::fd_set_ptr(rte.cast(), FD_RTE_ALIAS, al);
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
            let cp = expressions::copy_node(alias)?.cast::<c_void>();
            client::fd_set_ptr(rte.cast(), FD_RTE_ALIAS, cp);
        }
        Ok(())
    }
    fn query_id(&self, q: NodeOpt<'pg>) -> i64 {
        client::fd_get(q.cast(), FD_Q_QUERY_ID) as i64
    }
    fn stmt_rtable(&self, stmt: NodeOpt<'pg>) -> NodeOpt<'pg> {
        super::leaf::child(stmt, FD_PSTMT_RTABLE)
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
