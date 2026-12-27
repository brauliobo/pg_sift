#![cfg(feature = "host-pg")]
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::ir::ptr_u;
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::bridge::pg_ast::pg_list_from;
use crate::plan::cte::engines::resolve_values_rtes_rs;
use crate::plan::cte::leaf::{
    FD_CC_COPIES, FD_CC_READ, FD_CR_BODY_COPIES, FD_CR_COPIES, FD_CR_DEPS, FD_CR_EXP_COPIES,
    FD_CR_INLINED, FD_CR_MAT_AGG, FD_CR_RAISES, FD_CR_RAISES_BELOW, FD_CR_SCANNABLE, FD_CTE_NAME,
    FD_CTE_QUERY, FD_CTESCAN_ID, FD_CW_FOLDED_CACHE, FD_CW_PROOF_CX, FD_FROM_QUALS, FD_MEMO_WITHQ,
    FD_PLAN_ROWS, FD_PLAN_WIDTH, FD_PSTMT_RTABLE, FD_PSTMT_SUBPLANS, FD_Q_CTES, FD_Q_GCLAUSE,
    FD_Q_GSETS, FD_Q_HAS_AGGS, FD_Q_HAS_REC, FD_Q_JOINTREE, FD_RTE_COLCOLLS, FD_RTE_COLTYPES,
    FD_RTE_COLTYPMODS, FD_RTE_CTE_LVL, FD_RTE_CTENAME, FD_RTE_KIND, FD_RTE_SEC_BARRIER,
    FD_RTE_SELF_REF, FD_RTE_SUBQUERY, FD_SCAN_RELID, FD_SL_SUBSELECT, FD_SL_TESTEXPR,
    FD_SW_REWRITE, NK_QUERY, NK_SUBLINK, PG_RTE_RELATION, PG_RTE_SUBQUERY, PG_RTE_TABLEFUNC,
    cstr_u64, fd_get, fd_set, folded_cache_new, node_tags, p_lappend, p_list_free, p_list_len,
    p_list_nth, p_list_vec, with_cstr,
};
use crate::plan::cte::tree::{PlanWalkAct, body_may_raise, stmt_walk};
use crate::plan::host::client;
use crate::plan::host::client::read;
use crate::plan::host::cte;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use sift_host::SiftError;
use sift_plan_ir::cte::hoist_driver::run_sublink_hoistable;
use sift_plan_ir::cte::read_eval_driver::run_cte_inlined;
use sift_plan_ir::cte::scan_driver::{
    CteScanHost, LateralWorkEvent, ScanCteReadSnap, TuplestoreSubplanCostInput,
    compute_tuplestore_cost, eval_repeated_lateral_work,
};
use sift_plan_ir::pg_ast::PgPtr;
pub fn enter_proof_cx_rs(w: u64) -> Result<u64, SiftError> {
    let old_cx = expressions::current_context()?;
    let pcx = fd_get(w, FD_CW_PROOF_CX);
    if pcx == 0 {
        let new_cx = expressions::proof_context(old_cx)?;
        fd_set(w, FD_CW_PROOF_CX, new_cx)?;
        expressions::switch_context(new_cx)?;
        let fc = folded_cache_new()?;
        fd_set(w, FD_CW_FOLDED_CACHE, ptr_u(fc))?;
    } else {
        expressions::switch_context(pcx)?;
    }
    Ok(old_cx)
}
pub fn plan_has_repeated_lateral_work_rs(stmt: u64, memo: u64) -> Result<bool, SiftError> {
    if stmt == 0 {
        return Ok(false);
    }
    let rtable = fd_get(stmt, FD_PSTMT_RTABLE);
    let rlen = p_list_len(rtable);
    let mut events = Vec::new();
    stmt_walk(stmt, &mut |p, in_nl_inner| {
        let (_, _, pk) = node_tags(p);
        if pk == 20 && (expressions::scan_flags(p)? & 1) != 0 {
            return Ok(PlanWalkAct::Skip);
        }
        if pk == 28 || pk == 29 {
            events.push(LateralWorkEvent { kind: 1, relid: 0 });
        } else if in_nl_inner && pk == 30 {
            events.push(LateralWorkEvent { kind: 2, relid: 0 });
        } else if matches!(pk, 17 | 18 | 19 | 25) {
            let rti = fd_get(p, FD_SCAN_RELID) as usize;
            if rti >= 1 && rti <= rlen {
                let rte = p_list_nth(rtable, rti - 1);
                if read::rte_kind(rte) == PG_RTE_RELATION {
                    let relid = read::rte_relid(rte) as u32;
                    if cte::plan(&[5, memo, u64::from(relid), 0, 0, 0, 0, 0])?[0] != 0 {
                        events.push(LateralWorkEvent { kind: 3, relid });
                    }
                }
            }
        }
        Ok(PlanWalkAct::Continue)
    })?;
    Ok(eval_repeated_lateral_work(&events))
}
pub fn tuplestore_cost_rs(stmt: u64, shared_names: u64) -> Result<f64, SiftError> {
    let subplans = fd_get(stmt, FD_PSTMT_SUBPLANS);
    let nsub = p_list_len(subplans);
    if nsub == 0 || shared_names == 0 {
        return Ok(0.0);
    }
    let names: Vec<String> = p_list_vec(shared_names).into_iter().map(cstr_u64).collect();
    let rtable = fd_get(stmt, FD_PSTMT_RTABLE);
    let rlen = p_list_len(rtable);
    let mut readers = vec![0i32; nsub];
    stmt_walk(stmt, &mut |p, _| {
        let (_, _, pk) = node_tags(p);
        if pk == 9 {
            let pid = fd_get(p, FD_CTESCAN_ID) as i32;
            let srid = fd_get(p, FD_SCAN_RELID) as usize;
            if pid >= 1 && (pid as usize) <= nsub && srid >= 1 && srid <= rlen {
                let rte = p_list_nth(rtable, srid - 1);
                let cn_ptr = fd_get(rte, FD_RTE_CTENAME);
                if cn_ptr != 0 {
                    let cn = cstr_u64(cn_ptr);
                    for nm in &names {
                        if nm == &cn {
                            readers[(pid - 1) as usize] += 1;
                        }
                    }
                }
            }
        }
        Ok(PlanWalkAct::Continue)
    })?;
    let mut subs = Vec::with_capacity(nsub);
    for (i, &rc) in readers.iter().enumerate() {
        let sp = p_list_nth(subplans, i);
        subs.push(TuplestoreSubplanCostInput {
            plan_rows: f64::from_bits(fd_get(sp, FD_PLAN_ROWS)),
            plan_width: fd_get(sp, FD_PLAN_WIDTH) as i32,
            readers: rc,
        });
    }
    let cp = crate::plan::host::snapshot::planner_settings();
    Ok(compute_tuplestore_cost(
        &subs,
        cp.tuple_cost,
        cp.seq_cost,
        cp.work_mem as f64,
        (cp.block_size & 0xffff_ffff) as f64,
    ))
}
impl CteScanHost for PgCteHost {
    fn rel_scannable_memo(&mut self, memo: PgPtr, relid: u32) -> Result<bool, SiftError> {
        Ok(cte::plan(&[5, ptr_u(memo), u64::from(relid), 0, 0, 0, 0, 0])?[0] != 0)
    }
    fn register_ctes(&mut self, memo: PgPtr, q: PgPtr) -> Result<(), SiftError> {
        cte::plan(&[6, ptr_u(memo), 0, 0, 0, 0, 0, 0])?;
        let wq = p_lappend(client::fd_get(memo.raw.cast(), FD_MEMO_WITHQ), ptr_u(q))?;
        client::fd_set(memo.raw.cast(), FD_MEMO_WITHQ, wq);
        for cte in p_list_vec(client::fd_get(q.raw.cast(), FD_Q_CTES)) {
            let nm = fd_get(cte, FD_CTE_NAME);
            cte::plan(&[6, ptr_u(memo), 1, ptr_u(q), nm, cte, 0, 0])?;
        }
        Ok(())
    }
    fn cte_memo_enter(
        &mut self,
        memo: PgPtr,
        owner: PgPtr,
        cte: PgPtr,
    ) -> Result<(PgPtr, bool), SiftError> {
        let o = cte::plan(&[6, ptr_u(memo), 2, ptr_u(owner), ptr_u(cte), 0, 0, 0])?;
        Ok((pg_ptr(o[1]), o[0] != 0))
    }
    fn cte_memo_read_snap(&self, read: PgPtr) -> ScanCteReadSnap {
        if read.is_null() {
            return ScanCteReadSnap::default();
        }
        ScanCteReadSnap {
            ptr: read,
            scannable: client::fd_get(read.raw.cast(), FD_CR_SCANNABLE) != 0,
            mat_agg_producer: client::fd_get(read.raw.cast(), FD_CR_MAT_AGG) != 0,
            inlined: client::fd_get(read.raw.cast(), FD_CR_INLINED) != 0,
            raises_below: client::fd_get(read.raw.cast(), FD_CR_RAISES_BELOW) != 0,
            raises: client::fd_get(read.raw.cast(), FD_CR_RAISES) != 0,
            copies: client::fd_get(read.raw.cast(), FD_CR_COPIES) as i32,
            expanded_copies: client::fd_get(read.raw.cast(), FD_CR_EXP_COPIES) as i32,
            deps: super::leaf::child(read, FD_CR_DEPS),
        }
    }
    fn cte_memo_lookup(
        &self,
        memo: PgPtr,
        owner: PgPtr,
        name: &str,
    ) -> Option<(PgPtr, bool, PgPtr)> {
        let o = with_cstr(name, |s| {
            cte::plan(&[6, ptr_u(memo), 3, ptr_u(owner), s, 0, 0, 0])
        })
        .ok()?;
        (o[0] != 0).then_some((pg_ptr(o[0]), o[1] != 0, pg_ptr(o[2])))
    }
    fn add_cte_copies(
        &mut self,
        body_read: PgPtr,
        target_read: PgPtr,
        copies: i32,
    ) -> Result<(), SiftError> {
        cte::plan(&[
            7,
            ptr_u(body_read),
            ptr_u(target_read),
            copies as i64 as u64,
            0,
            0,
            0,
            0,
        ])?;
        Ok(())
    }
    fn add_body_copies(&mut self, body_read: PgPtr, src_read: PgPtr) -> Result<(), SiftError> {
        for entry in p_list_vec(client::fd_get(src_read.raw.cast(), FD_CR_BODY_COPIES)) {
            let tg = fd_get(entry, FD_CC_READ);
            let cp = fd_get(entry, FD_CC_COPIES);
            cte::plan(&[7, ptr_u(body_read), tg, cp, 0, 0, 0, 0])?;
        }
        Ok(())
    }
    fn cte_hoist_quals(&mut self, owner: PgPtr, cte: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let body = client::fd_get(cte.raw.cast(), FD_CTE_QUERY);
        let quals = fd_get(fd_get(body, FD_Q_JOINTREE), FD_FROM_QUALS);
        let lp = ptr_u(expressions::implicit_ands(pg_ptr(quals))?);
        let mut out = Vec::new();
        for q in p_list_vec(lp) {
            if node_tags(q).1 == NK_SUBLINK
                && run_sublink_hoistable(self, pg_ptr(q), false, owner, cte)?
            {
                out.push(pg_ptr(q));
            }
        }
        Ok(out)
    }
    fn cte_finish_and_mark(
        &mut self,
        walk: PgPtr,
        owner: PgPtr,
        cte: PgPtr,
        read: PgPtr,
        outer: &[PgPtr],
        scannable: bool,
        mat_agg_producer: bool,
        copies: i32,
        raises_below: bool,
        deps: &[PgPtr],
    ) -> Result<(), SiftError> {
        let deps_list = ptr_u(pg_list_from(deps.iter().copied())?);
        client::fd_set(read.raw.cast(), FD_CR_SCANNABLE, u64::from(scannable));
        client::fd_set(read.raw.cast(), FD_CR_MAT_AGG, u64::from(mat_agg_producer));
        client::fd_set(read.raw.cast(), FD_CR_COPIES, copies as i64 as u64);
        client::fd_set(read.raw.cast(), FD_CR_RAISES_BELOW, u64::from(raises_below));
        client::fd_set(read.raw.cast(), FD_CR_DEPS, deps_list);
        let rw = client::fd_get(walk.raw.cast(), FD_SW_REWRITE);
        let old_cx = if rw != 0 { enter_proof_cx_rs(rw)? } else { 0 };
        let cteq = client::fd_get(cte.raw.cast(), FD_CTE_QUERY);
        let raises = if node_tags(cteq).1 == NK_QUERY {
            let parents = ptr_u(pg_list_from(outer.iter().rev().copied())?);
            let chk = resolve_values_rtes_rs(cteq, parents)?;
            let r = body_may_raise(chk)?;
            p_list_free(parents);
            r
        } else {
            checks::query_raises(cteq)? != 0
        };
        client::fd_set(read.raw.cast(), FD_CR_RAISES, u64::from(raises));
        if old_cx != 0 {
            expressions::switch_context(old_cx)?;
        }
        cte::plan(&[
            8,
            ptr_u(walk),
            ptr_u(owner),
            ptr_u(cte),
            ptr_u(read),
            0,
            0,
            0,
        ])?;
        if client::fd_get(read.raw.cast(), FD_CR_INLINED) == 0 {
            let is_agg = node_tags(cteq).1 == NK_QUERY
                && (fd_get(cteq, FD_Q_HAS_AGGS) != 0
                    || fd_get(cteq, FD_Q_GCLAUSE) != 0
                    || fd_get(cteq, FD_Q_GSETS) != 0);
            let sc = client::fd_get(read.raw.cast(), FD_CR_SCANNABLE) != 0
                || client::fd_get(read.raw.cast(), FD_CR_MAT_AGG) != 0;
            client::fd_set(read.raw.cast(), FD_CR_MAT_AGG, u64::from(sc && is_agg));
        }
        Ok(())
    }
    fn collect_sublinks(
        &mut self,
        node: PgPtr,
        is_query: bool,
        is_rte: bool,
    ) -> Result<Vec<PgPtr>, SiftError> {
        let mode = if is_query {
            1
        } else if is_rte {
            2
        } else {
            0
        };
        let lp = checks::sublinks(ptr_u(node), mode)?;
        Ok(p_list_vec(lp).into_iter().map(pg_ptr).collect())
    }
    fn sublink_parts(&self, sl: PgPtr) -> (PgPtr, PgPtr) {
        if sl.is_null() {
            return (PgPtr::default(), PgPtr::default());
        }
        (
            super::leaf::child(sl, FD_SL_SUBSELECT),
            super::leaf::child(sl, FD_SL_TESTEXPR),
        )
    }
    fn query_has_recursive(&self, q: PgPtr) -> bool {
        client::fd_get(q.raw.cast(), FD_Q_HAS_REC) != 0
    }
    fn cte_inlined(&mut self, cte: PgPtr) -> Result<bool, SiftError> {
        run_cte_inlined(self, cte)
    }
    fn move_reader_inline_cte(&mut self, rte: PgPtr, cte: PgPtr) -> Result<(), SiftError> {
        let lvl = client::fd_get(rte.raw.cast(), FD_RTE_CTE_LVL);
        let cq = client::fd_get(cte.raw.cast(), FD_CTE_QUERY);
        if lvl > 0 {
            pg::ast_increment_levels(cq as *mut _, i64::from(lvl as i32), i64::from(1))?;
        }
        client::fd_set(rte.raw.cast(), FD_RTE_KIND, PG_RTE_SUBQUERY);
        client::fd_set(rte.raw.cast(), FD_RTE_SUBQUERY, cq);
        client::fd_set(rte.raw.cast(), FD_RTE_SEC_BARRIER, 0);
        client::fd_set(rte.raw.cast(), FD_RTE_CTENAME, 0);
        client::fd_set(rte.raw.cast(), FD_RTE_CTE_LVL, 0);
        client::fd_set(rte.raw.cast(), FD_RTE_SELF_REF, 0);
        client::fd_set(rte.raw.cast(), FD_RTE_COLTYPES, 0);
        client::fd_set(rte.raw.cast(), FD_RTE_COLTYPMODS, 0);
        client::fd_set(rte.raw.cast(), FD_RTE_COLCOLLS, 0);
        Ok(())
    }
    fn set_query_ctes(&mut self, q: PgPtr, kept: &[PgPtr]) -> Result<(), SiftError> {
        let nl = ptr_u(pg_list_from(kept.iter().copied())?);
        p_list_free(client::fd_get(q.raw.cast(), FD_Q_CTES));
        client::fd_set(q.raw.cast(), FD_Q_CTES, nl);
        Ok(())
    }
    fn rte_is_tablefunc(&self, rte: PgPtr) -> bool {
        read::rte_kind(ptr_u(rte)) == PG_RTE_TABLEFUNC
    }
    fn cte_targetlist_may_raise(&mut self, body: PgPtr) -> Result<bool, SiftError> {
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let nq = expressions::alloc_zero(q_sz)?;
        expressions::copy_bytes(nq, ptr_u(body), q_sz)?;
        fd_set(nq, FD_Q_JOINTREE, 0)?;
        let r = checks::query_expr_raises(pg_ptr(nq), pg_ptr(read::query_target_list(nq)))? != 0;
        pg::free(nq as *mut _)?;
        Ok(r)
    }
    fn cte_read_max_steps(&self) -> u64 {
        crate::plan::host::snapshot::plan_limits().cte_steps
    }
}
