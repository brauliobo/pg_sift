#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::bridge::pg_ast::{PgCteHost, pg_list_from};
use crate::plan::cte::engines::resolve_values_rtes_rs;
use crate::plan::cte::leaf::{
    FD_CC_COPIES, FD_CC_READ, FD_CR_BODY_COPIES, FD_CR_COPIES, FD_CR_DEPS, FD_CR_EXP_COPIES, FD_CR_INLINED,
    FD_CR_MAT_AGG, FD_CR_RAISES, FD_CR_RAISES_BELOW, FD_CR_SCANNABLE, FD_CTE_NAME, FD_CTE_QUERY, FD_CTESCAN_ID,
    FD_CW_FOLDED_CACHE, FD_CW_PROOF_CX, FD_FROM_QUALS, FD_MEMO_WITHQ, FD_PLAN_ROWS, FD_PLAN_WIDTH, FD_PSTMT_RTABLE,
    FD_PSTMT_SUBPLANS, FD_Q_CTES, FD_Q_GCLAUSE, FD_Q_GSETS, FD_Q_HAS_AGGS, FD_Q_HAS_REC, FD_Q_JOINTREE,
    FD_RTE_COLCOLLS, FD_RTE_COLTYPES, FD_RTE_COLTYPMODS, FD_RTE_CTE_LVL, FD_RTE_CTENAME, FD_RTE_KIND,
    FD_RTE_SEC_BARRIER, FD_RTE_SELF_REF, FD_RTE_SUBQUERY, FD_SCAN_RELID, FD_SL_SUBSELECT, FD_SL_TESTEXPR,
    FD_SW_REWRITE, NK_QUERY, NK_SUBLINK, PG_RTE_RELATION, PG_RTE_SUBQUERY, PG_RTE_TABLEFUNC, cstr_string, fd_get,
    fd_ptr, fd_set_ptr, folded_cache_new, node_tags, p_lappend, p_list_free, p_list_len, p_list_nth, p_list_slice,
    with_cstr,
};
use crate::plan::cte::tree::{PlanWalkAct, body_may_raise, stmt_walk};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, cte, pg, snapshot};
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_plan_ir::cte::hoist_driver::run_sublink_hoistable;

use sift_plan_ir::cte::scan_driver::{
    CteScanHost, LateralWorkEvent, ScanCteReadSnap, TuplestoreSubplanCostInput, compute_tuplestore_cost,
    eval_repeated_lateral_work,
};

pub fn enter_proof_cx_rs(w: *mut PgNode) -> Result<sift_pg_base::pg::PgMcxtGuard, SiftError> {
    let pcx = fd_ptr(w, FD_CW_PROOF_CX);
    if pcx.is_null() {
        let old_cx = expressions::current_context()?;
        let new_cx = expressions::proof_context(old_cx)?;
        fd_set_ptr(w, FD_CW_PROOF_CX, new_cx);
        let guard = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(new_cx.cast()) };
        let fc = folded_cache_new()?;
        fd_set_ptr(w, FD_CW_FOLDED_CACHE, fc.cast::<PgNode>());
        Ok(guard)
    } else {
        Ok(unsafe { sift_pg_base::pg::PgMcxtGuard::switch(pcx.cast()) })
    }
}
pub fn plan_has_repeated_lateral_work_rs(
    stmt: PgRef<'_, sift_pg_sys::pg::PlannedStmt>,
    memo: PgRef<'_, crate::plan::ir::emit::CScanMemo>,
) -> Result<bool, SiftError> {
    let rtable = fd_ptr(stmt.as_ptr().cast(), FD_PSTMT_RTABLE);
    let rlen = p_list_len(rtable);
    let mut events = Vec::new();
    stmt_walk(stmt.as_ptr().cast(), &mut |p, in_nl_inner| {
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
                let rte = p_list_nth(rtable, rti - 1).cast::<PgNode>();
                if read::rte_kind(rte) == PG_RTE_RELATION {
                    let relid = read::rte_relid(rte) as u32;
                    if PgCteHost::default()
                        .rel_scannable_memo(unsafe { borrow_node(memo.as_ptr().cast::<PgNode>()) }, relid)?
                    {
                        events.push(LateralWorkEvent { kind: 3, relid });
                    }
                }
            }
        }
        Ok(PlanWalkAct::Continue)
    })?;
    Ok(eval_repeated_lateral_work(&events))
}
pub fn tuplestore_cost_rs(
    stmt: PgRef<'_, PgNode>,
    shared_names: sift_pg_base::pg::borrow::PgListRef<'_, core::ffi::c_char>,
) -> Result<f64, SiftError> {
    let stmt_p = stmt.as_ptr();
    let subplans = fd_ptr(stmt_p, FD_PSTMT_SUBPLANS);
    let nsub = p_list_len(subplans);
    if nsub == 0 || shared_names.is_empty() {
        return Ok(0.0);
    }
    let names: Vec<String> = shared_names.iter().map(cstr_string).collect();
    let rtable = fd_ptr(stmt_p, FD_PSTMT_RTABLE);
    let rlen = p_list_len(rtable);
    let mut readers = vec![0i32; nsub];
    stmt_walk(stmt_p, &mut |p, _| {
        let (_, _, pk) = node_tags(p);
        if pk == 9 {
            let pid = fd_get(p, FD_CTESCAN_ID) as i32;
            let srid = fd_get(p, FD_SCAN_RELID) as usize;
            if pid >= 1 && (pid as usize) <= nsub && srid >= 1 && srid <= rlen {
                let rte = p_list_nth(rtable, srid - 1);
                let cn_ptr = fd_ptr(rte, FD_RTE_CTENAME);
                if !cn_ptr.is_null() {
                    // SAFETY: `cn_ptr` is a live NUL-terminated CTE name string on `rte`.
                    let cn = cstr_string(unsafe { PgRef::from_raw(cn_ptr.cast()) });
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
        let sp = p_list_nth(subplans, i).cast::<PgNode>();
        subs.push(TuplestoreSubplanCostInput {
            plan_rows: f64::from_bits(fd_get(sp, FD_PLAN_ROWS)),
            plan_width: fd_get(sp, FD_PLAN_WIDTH) as i32,
            readers: rc,
        });
    }
    let cp = snapshot::planner_settings();
    Ok(compute_tuplestore_cost(
        &subs,
        cp.tuple_cost,
        cp.seq_cost,
        cp.work_mem as f64,
        (cp.block_size & 0xffff_ffff) as f64,
    ))
}
impl<'pg> CteScanHost for PgCteHost<'pg> {
    fn register_ctes(&mut self, memo: NodeOpt<'pg>, q: NodeOpt<'pg>) -> Result<(), SiftError> {
        cte::plan(&[6, u64_p(memo.node()), 0, 0, 0, 0, 0, 0])?;
        let wq = p_lappend(client::fd_ptr(memo.node(), FD_MEMO_WITHQ), q.node())?;
        client::fd_set_ptr(memo.node(), FD_MEMO_WITHQ, wq);
        for &cte in p_list_slice(client::fd_ptr(q.node(), FD_Q_CTES)) {
            let nm = fd_get(cte, FD_CTE_NAME);
            cte::plan(&[6, u64_p(memo.node()), 1, u64_p(q.node()), nm, u64_p(cte), 0, 0])?;
        }
        Ok(())
    }
    fn cte_memo_enter(
        &mut self,
        memo: NodeOpt<'pg>,
        owner: NodeOpt<'pg>,
        cte: NodeOpt<'pg>,
    ) -> Result<(NodeOpt<'pg>, bool), SiftError> {
        let o = cte::plan(&[
            6,
            (memo.node()) as usize as u64,
            2,
            (owner.node()) as usize as u64,
            (cte.node()) as usize as u64,
            0,
            0,
            0,
        ])?;
        Ok((unsafe { borrow_node(o[1]) }, !o[0].is_null()))
    }
    fn cte_memo_read_snap(&self, read: NodeOpt<'pg>) -> ScanCteReadSnap<NodeOpt<'pg>> {
        if read.is_none() {
            return ScanCteReadSnap::default();
        }
        ScanCteReadSnap {
            ptr: read,
            scannable: client::fd_get(read.cast(), FD_CR_SCANNABLE) != 0,
            mat_agg_producer: client::fd_get(read.cast(), FD_CR_MAT_AGG) != 0,
            inlined: client::fd_get(read.cast(), FD_CR_INLINED) != 0,
            raises_below: client::fd_get(read.cast(), FD_CR_RAISES_BELOW) != 0,
            raises: client::fd_get(read.cast(), FD_CR_RAISES) != 0,
            copies: client::fd_get(read.cast(), FD_CR_COPIES) as i32,
            expanded_copies: client::fd_get(read.cast(), FD_CR_EXP_COPIES) as i32,
            deps: super::leaf::child(read, FD_CR_DEPS),
        }
    }
    fn cte_memo_lookup(
        &self,
        memo: NodeOpt<'pg>,
        owner: NodeOpt<'pg>,
        name: &str,
    ) -> Option<(NodeOpt<'pg>, bool, NodeOpt<'pg>)> {
        let o = with_cstr(name, |s| {
            cte::plan(&[
                6,
                (memo.node()) as usize as u64,
                3,
                (owner.node()) as usize as u64,
                (s) as usize as u64,
                0,
                0,
                0,
            ])
        })
        .ok()?;
        (!o[0].is_null()).then_some((unsafe { borrow_node(o[0]) }, !o[1].is_null(), unsafe { borrow_node(o[2]) }))
    }
    fn add_cte_copies(
        &mut self,
        body_read: NodeOpt<'pg>,
        target_read: NodeOpt<'pg>,
        copies: i32,
    ) -> Result<(), SiftError> {
        cte::plan(&[
            7,
            (body_read.node()) as usize as u64,
            (target_read.node()) as usize as u64,
            copies as i64 as u64,
            0,
            0,
            0,
            0,
        ])?;
        Ok(())
    }
    fn add_body_copies(&mut self, body_read: NodeOpt<'pg>, src_read: NodeOpt<'pg>) -> Result<(), SiftError> {
        for &entry in p_list_slice(client::fd_ptr(src_read.node(), FD_CR_BODY_COPIES)) {
            let tg = fd_get(entry, FD_CC_READ);
            let cp = fd_get(entry, FD_CC_COPIES);
            cte::plan(&[7, u64_p(body_read.node()), tg, cp, 0, 0, 0, 0])?;
        }
        Ok(())
    }
    fn cte_hoist_quals(&mut self, owner: NodeOpt<'pg>, cte: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let body = client::fd_ptr(cte.node(), FD_CTE_QUERY);
        let quals = fd_ptr(fd_ptr(body, FD_Q_JOINTREE), FD_FROM_QUALS);
        let lp = expressions::implicit_ands(unsafe { borrow_node(quals) })?.node();
        let mut out = Vec::new();
        for &q in p_list_slice(lp) {
            if node_tags(q).1 == NK_SUBLINK
                && run_sublink_hoistable(self, unsafe { borrow_node(q) }, false, owner, cte)?
            {
                out.push(unsafe { borrow_node(q) });
            }
        }
        Ok(out)
    }
    fn cte_finish_and_mark(
        &mut self,
        walk: NodeOpt<'pg>,
        owner: NodeOpt<'pg>,
        cte: NodeOpt<'pg>,
        read: NodeOpt<'pg>,
        outer: &[NodeOpt<'pg>],
        scannable: bool,
        mat_agg_producer: bool,
        copies: i32,
        raises_below: bool,
        deps: &[NodeOpt<'pg>],
    ) -> Result<(), SiftError> {
        let deps_list = pg_list_from(deps.iter().copied())?.cast::<PgNode>();
        client::fd_set(read.cast(), FD_CR_SCANNABLE, u64::from(scannable));
        client::fd_set(read.cast(), FD_CR_MAT_AGG, u64::from(mat_agg_producer));
        client::fd_set(read.cast(), FD_CR_COPIES, copies as i64 as u64);
        client::fd_set(read.cast(), FD_CR_RAISES_BELOW, u64::from(raises_below));
        client::fd_set_ptr(read.cast(), FD_CR_DEPS, deps_list);
        let rw = client::fd_ptr(walk.cast(), FD_SW_REWRITE);
        let _proof_mcxt = (!rw.is_null()).then(|| enter_proof_cx_rs(rw)).transpose()?;
        let cteq = super::leaf::child(cte, FD_CTE_QUERY);
        let raises = if node_tags(cteq.node()).1 == NK_QUERY {
            let parents = pg_list_from(outer.iter().rev().copied())?;
            let chk = resolve_values_rtes_rs(cteq, parents)?;
            let r = body_may_raise(chk)?;
            p_list_free(parents.node());
            r
        } else {
            checks::query_raises(cteq)? != 0
        };
        client::fd_set(read.cast(), FD_CR_RAISES, u64::from(raises));
        drop(_proof_mcxt);
        cte::plan(&[
            8,
            (walk.node()) as usize as u64,
            (owner.node()) as usize as u64,
            (cte.node()) as usize as u64,
            (read.node()) as usize as u64,
            0,
            0,
            0,
        ])?;
        if client::fd_get(read.cast(), FD_CR_INLINED) == 0 {
            let is_agg = node_tags(cteq.node()).1 == NK_QUERY
                && (fd_get(cteq.node(), FD_Q_HAS_AGGS) != 0
                    || !fd_ptr(cteq.node(), FD_Q_GCLAUSE).is_null()
                    || fd_get(cteq.node(), FD_Q_GSETS) != 0);
            let sc =
                client::fd_get(read.cast(), FD_CR_SCANNABLE) != 0 || client::fd_get(read.cast(), FD_CR_MAT_AGG) != 0;
            client::fd_set(read.cast(), FD_CR_MAT_AGG, u64::from(sc && is_agg));
        }
        Ok(())
    }
    fn collect_sublinks(
        &mut self,
        node: NodeOpt<'pg>,
        is_query: bool,
        is_rte: bool,
    ) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let mode = if is_query {
            1
        } else if is_rte {
            2
        } else {
            0
        };
        let lp = checks::sublinks(node, mode)?;
        Ok(p_list_slice(lp).iter().copied().map(|p| unsafe { borrow_node(p) }).collect())
    }
    fn sublink_parts(&self, sl: NodeOpt<'pg>) -> (NodeOpt<'pg>, NodeOpt<'pg>) {
        if sl.is_none() {
            return (None, None);
        }
        (super::leaf::child(sl, FD_SL_SUBSELECT), super::leaf::child(sl, FD_SL_TESTEXPR))
    }
    fn move_reader_inline_cte(&mut self, rte: NodeOpt<'pg>, cte: NodeOpt<'pg>) -> Result<(), SiftError> {
        let lvl = client::fd_get(rte.cast(), FD_RTE_CTE_LVL);
        let cq = client::fd_ptr(cte.cast(), FD_CTE_QUERY);
        if lvl > 0 {
            pg::ast_increment_levels(cq, i64::from(lvl as i32), i64::from(1))?;
        }
        client::fd_set(rte.cast(), FD_RTE_KIND, PG_RTE_SUBQUERY);
        client::fd_set_ptr(rte.cast(), FD_RTE_SUBQUERY, cq);
        client::fd_set(rte.cast(), FD_RTE_SEC_BARRIER, 0);
        for field in
            [FD_RTE_CTENAME, FD_RTE_CTE_LVL, FD_RTE_SELF_REF, FD_RTE_COLTYPES, FD_RTE_COLTYPMODS, FD_RTE_COLCOLLS]
        {
            client::fd_set(rte.cast(), field, 0);
        }
        Ok(())
    }
    fn set_query_ctes(&mut self, q: NodeOpt<'pg>, kept: &[NodeOpt<'pg>]) -> Result<(), SiftError> {
        let nl = pg_list_from(kept.iter().copied())?.cast::<PgNode>();
        p_list_free(client::fd_ptr(q.cast(), FD_Q_CTES));
        client::fd_set_ptr(q.cast(), FD_Q_CTES, nl);
        Ok(())
    }
    fn cte_targetlist_may_raise(&mut self, body: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let nq = expressions::alloc_zero(q_sz)?.cast::<PgNode>();
        expressions::copy_bytes((nq).cast(), body.cast(), q_sz)?;
        fd_set_ptr(nq, FD_Q_JOINTREE, core::ptr::null_mut::<c_void>());
        let r =
            checks::query_expr_raises(unsafe { borrow_node(nq) }, unsafe { borrow_node(read::query_target_list(nq)) })?
                != 0;
        pg::free(nq.cast::<PgNode>())?;
        Ok(r)
    }
    fn query_has_recursive(&self, q: NodeOpt<'pg>) -> bool {
        client::fd_get(q.cast(), FD_Q_HAS_REC) != 0
    }
    fn rte_is_tablefunc(&self, rte: NodeOpt<'pg>) -> bool {
        read::rte_kind(rte.node()) == PG_RTE_TABLEFUNC
    }
    fn cte_read_max_steps(&self) -> u64 {
        snapshot::plan_limits().cte_steps
    }
    fn rel_scannable_memo(&mut self, memo: NodeOpt<'pg>, relid: u32) -> Result<bool, SiftError> {
        Ok(!cte::plan(&[5, (memo.node()) as usize as u64, u64::from(relid), 0, 0, 0, 0, 0])?[0].is_null())
    }
}
