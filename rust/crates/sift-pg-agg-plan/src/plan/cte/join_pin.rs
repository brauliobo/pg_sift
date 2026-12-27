#![cfg(feature = "host-pg")]
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::ir::ptr_u;
use crate::plan::bridge::pg_ast::pg_list_from;
use crate::plan::bridge::pg_ast::{PgCteHost, pg_contain_volatile};
use crate::plan::cte::engines::{
    run_series_nonempty_direct, run_target_series_nonempty_direct, run_values_query_quiet_direct,
};
use crate::plan::cte::leaf::{
    FD_ALIAS_COLNAMES, FD_ALIAS_NAME, FD_PSTMT_RTABLE, FD_Q_QUERY_ID, FD_Q_RTABLE, FD_RTE_ALIAS,
    FD_RTE_EREF, FD_SL_SUBSELECT, FD_SL_TESTEXPR, FD_SL_TYPE, PG_SL_ANY, ScanOriginRs, cstr_u64,
    fd_get, fd_set, join_origins_new, join_origins_ref, p_list_free, p_list_vec, with_cstr,
    with_join_origins_mut,
};
use crate::plan::cte::tree::body_may_raise;
use crate::plan::host::client;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use sift_host::SiftError;
use sift_plan_ir::cte::join_pin_driver::{
    CteJoinPinHost, PinOriginSnap, PinRteAliasInfo, PinSublinkInfo, parse_scan_origin_id,
};
use sift_plan_ir::cte::props_driver::run_series_query_safe;
use sift_plan_ir::cte::read_eval_driver::run_cte_union_all;
use sift_plan_ir::pg_ast::PgPtr;
impl CteJoinPinHost for PgCteHost {
    fn alloc_origins(&mut self) -> Result<PgPtr, SiftError> {
        join_origins_new()
    }
    fn query_id(&self, q: PgPtr) -> i64 {
        client::fd_get(q.raw.cast(), FD_Q_QUERY_ID) as i64
    }
    fn set_query_id(&mut self, q: PgPtr, qid: i64) -> Result<(), SiftError> {
        client::fd_set(q.raw.cast(), FD_Q_QUERY_ID, qid as u64);
        Ok(())
    }
    fn cte_union_all(&mut self, setops: PgPtr) -> Result<bool, SiftError> {
        run_cte_union_all(self, setops)
    }
    fn body_raises_non_union(&mut self, q: PgPtr, ancestors: &[PgPtr]) -> Result<bool, SiftError> {
        let anc_list = ptr_u(pg_list_from(ancestors.iter().copied())?);
        let resolved = crate::plan::cte::engines::resolve_values_rtes_rs(ptr_u(q), anc_list)?;
        let raises = body_may_raise(resolved)?
            && !run_values_query_quiet_direct(
                ptr_u(q),
                crate::plan::cte::leaf::p_list_slice(anc_list),
            )?
            && !run_series_query_safe(self, q, pg_ptr(anc_list))?;
        p_list_free(anc_list);
        Ok(raises)
    }
    fn union_shell_raises(&mut self, q: PgPtr) -> Result<bool, SiftError> {
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let shell = expressions::alloc_zero(q_sz)?;
        expressions::copy_bytes(shell, ptr_u(q), q_sz)?;
        fd_set(shell, FD_Q_RTABLE, 0)?;
        let r = checks::query_raises(shell)? != 0;
        pg::free(shell as *mut _)?;
        Ok(r)
    }
    fn body_exact_bounded(
        &mut self,
        top: PgPtr,
        parents_top: &[PgPtr],
        cte: PgPtr,
    ) -> Result<bool, SiftError> {
        let stk = ptr_u(pg_list_from(parents_top.iter().copied())?);
        let ok = checks::exact_bounded(ptr_u(top), stk, ptr_u(cte))? != 0;
        p_list_free(stk);
        Ok(ok)
    }
    fn series_nonempty(&mut self, body: PgPtr, outer: &[PgPtr]) -> Result<bool, SiftError> {
        let raw: Vec<u64> = outer.iter().copied().map(ptr_u).collect();
        if run_target_series_nonempty_direct(ptr_u(body), &raw)? {
            return Ok(true);
        }
        run_series_nonempty_direct(self, ptr_u(body), &raw)
    }
    fn origins_find_or_add_cte(
        &mut self,
        origins: PgPtr,
        cte: PgPtr,
    ) -> Result<(i32, bool), SiftError> {
        Ok(with_join_origins_mut(origins, |o| {
            if let Some(pos) = o.ctes.iter().position(|&c| c == cte) {
                return ((pos + 1) as i32, true);
            }
            o.ctes.push(cte);
            (o.ctes.len() as i32, false)
        })
        .unwrap_or((0, false)))
    }
    fn origins_mark_cte_flag(
        &mut self,
        origins: PgPtr,
        id: i32,
        raising: bool,
    ) -> Result<(), SiftError> {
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
        origins: PgPtr,
        rte: PgPtr,
        cte: PgPtr,
        cte_owner: PgPtr,
        cte_ancestors: &[PgPtr],
        cte_id: i32,
    ) -> Result<(PgPtr, i32), SiftError> {
        let orig_alias = pg_ptr(client::fd_get(rte.raw.cast(), FD_RTE_ALIAS));
        Ok(with_join_origins_mut(origins, |o| {
            let id = o.scans.len() as i32;
            let boxed = Box::new(ScanOriginRs {
                id,
                cte_id,
                rte,
                cte,
                cte_owner,
                cte_ancestors: cte_ancestors.to_vec(),
                orig_alias,
            });
            let stable_ptr = core::ptr::from_ref(boxed.as_ref()) as usize as u64;
            o.scans.push(boxed);
            (pg_ptr(stable_ptr), id)
        })
        .unwrap_or((PgPtr::default(), 0)))
    }
    fn origins_reserve_query(&mut self, origins: PgPtr) -> Result<i32, SiftError> {
        Ok(with_join_origins_mut(origins, |o| {
            let id = o.queries.len() as i32;
            o.queries.push(Vec::new());
            id
        })
        .unwrap_or(0))
    }
    fn origins_set_query_scans(
        &mut self,
        origins: PgPtr,
        id: i32,
        scans: &[PgPtr],
    ) -> Result<(), SiftError> {
        let _ = with_join_origins_mut(origins, |o| {
            if let Some(slot) = o.queries.get_mut(id as usize) {
                *slot = scans.to_vec();
            }
        });
        Ok(())
    }
    fn origins_query_scans(&self, origins: PgPtr, qid: i32) -> Vec<PinOriginSnap> {
        let Some(o) = join_origins_ref(origins) else {
            return Vec::new();
        };
        let Some(ptrs) = o.queries.get(qid as usize) else {
            return Vec::new();
        };
        ptrs.iter()
            .filter(|p| !p.is_null())
            .map(|p| {
                let so = unsafe { &*(p.raw.cast::<ScanOriginRs>().cast_const()) };
                PinOriginSnap {
                    id: so.id,
                    rte: so.rte,
                    cte_owner: so.cte_owner,
                    ancestors_len: so.cte_ancestors.len(),
                }
            })
            .collect()
    }
    fn origins_mark_quiet_lookup(&mut self, origins: PgPtr, id: i32) -> Result<(), SiftError> {
        let _ = with_join_origins_mut(origins, |o| {
            o.quiet_lookups.insert(id);
        });
        Ok(())
    }
    fn sublink_info(&self, sl: PgPtr) -> PinSublinkInfo {
        if sl.is_null() {
            return PinSublinkInfo::default();
        }
        PinSublinkInfo {
            is_any: client::fd_get(sl.raw.cast(), FD_SL_TYPE) == PG_SL_ANY,
            subselect: pg_ptr(client::fd_get(sl.raw.cast(), FD_SL_SUBSELECT)),
            testexpr: pg_ptr(client::fd_get(sl.raw.cast(), FD_SL_TESTEXPR)),
        }
    }
    fn collect_sublinks(&mut self, node: PgPtr, is_query: bool) -> Result<Vec<PgPtr>, SiftError> {
        let lp = checks::sublinks(ptr_u(node), u64::from(is_query))?;
        Ok(p_list_vec(lp).into_iter().map(pg_ptr).collect())
    }
    fn sublink_is_quiet_lookup(&mut self, sl: PgPtr, stack: &[PgPtr]) -> Result<bool, SiftError> {
        let sub = client::fd_get(sl.raw.cast(), FD_SL_SUBSELECT);
        if checks::outer_vars(sub, 0)? != 0 || pg_contain_volatile(sl)? {
            return Ok(false);
        }
        let stk = ptr_u(pg_list_from(stack.iter().copied())?);
        let raises =
            checks::body_raises(pg_ptr(stk), Default::default(), sl, Default::default(), 0)? != 0;
        p_list_free(stk);
        Ok(!raises)
    }
    fn rte_alias_info(&self, rte: PgPtr) -> PinRteAliasInfo {
        let alias = client::fd_get(rte.raw.cast(), FD_RTE_ALIAS);
        let eref = client::fd_get(rte.raw.cast(), FD_RTE_EREF);
        PinRteAliasInfo {
            alias_ptr: pg_ptr(alias),
            alias_name: if alias != 0 {
                cstr_u64(fd_get(alias, FD_ALIAS_NAME))
            } else {
                String::new()
            },
            eref_aliasname: if eref != 0 {
                cstr_u64(fd_get(eref, FD_ALIAS_NAME))
            } else {
                String::new()
            },
        }
    }
    fn set_rte_origin_tag(&mut self, rte: PgPtr, name: &str) -> Result<(), SiftError> {
        let old = client::fd_get(rte.raw.cast(), FD_RTE_ALIAS);
        let colnames = if old != 0 {
            fd_get(old, FD_ALIAS_COLNAMES)
        } else {
            0
        };
        let al = with_cstr(name, |s| {
            expressions::make_alias(pg_ptr(s), pg_ptr(colnames)).map(ptr_u)
        })?;
        client::fd_set(rte.raw.cast(), FD_RTE_ALIAS, al);
        Ok(())
    }
    fn stmt_rtable(&self, stmt: PgPtr) -> PgPtr {
        pg_ptr(client::fd_get(stmt.raw.cast(), FD_PSTMT_RTABLE))
    }
    fn restore_rte_from_origin(
        &mut self,
        rte: PgPtr,
        origins: PgPtr,
        scan_id: i32,
    ) -> Result<(), SiftError> {
        let Some(o) = join_origins_ref(origins) else {
            return Ok(());
        };
        if let Some(so) = o.scans.get(scan_id as usize) {
            let cp = ptr_u(expressions::copy_node(so.orig_alias)?);
            client::fd_set(rte.raw.cast(), FD_RTE_ALIAS, cp);
        }
        Ok(())
    }
}
pub fn scan_origin_id_rs(rte: u64) -> i32 {
    if rte == 0 {
        return -1;
    }
    let al = fd_get(rte, FD_RTE_ALIAS);
    if al == 0 {
        return -1;
    }
    let nm = cstr_u64(fd_get(al, FD_ALIAS_NAME));
    parse_scan_origin_id(&nm)
}
