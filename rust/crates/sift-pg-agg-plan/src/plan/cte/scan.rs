#![cfg(feature = "host-pg")]
use crate::pg::{NodeOpt, borrow_node, opt_abi, required_node};
use crate::plan::bridge::pg_ast::{PgCteHost, pg_list_from};
use crate::plan::cte::engines::resolve_values_rtes_rs;
use crate::plan::cte::leaf::{
    NK_QUERY, NK_SUBLINK, PG_RTE_RELATION, PG_RTE_TABLEFUNC, cstr_string, folded_cache_new, node_tags, p_lappend,
    p_list_free, with_cstr,
};
use crate::plan::cte::tree::{PlanWalkAct, body_may_raise, stmt_walk};
use crate::plan::fields::{child, field, required, set_fields, typed};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg as host_pg;
use crate::plan::host::scope::run;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{pg, snapshot};
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
use sift_plan_ir::cte::hoist_driver::run_sublink_hoistable;
use sift_plan_ir::cte::scan_driver::{
    CteScanHost, LateralWorkEvent, ScanCteReadSnap, TuplestoreSubplanCostInput, compute_tuplestore_cost,
    eval_repeated_lateral_work,
};

pub(crate) fn enter_proof_cx_rs(
    state: &mut crate::plan::ir::emit::CCteWalk,
) -> Result<sift_pg_base::pg::PgMcxtGuard, SiftError> {
    let pcx = state.proof_cx;
    let cx = if pcx.is_null() {
        let old_cx = expressions::current_context()?.as_ptr().cast::<PgNode>();
        let new_cx = expressions::proof_context(old_cx)?;
        state.proof_cx = new_cx.cast();
        new_cx.cast()
    } else {
        pcx.cast()
    };
    let guard = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
    if pcx.is_null() {
        state.folded_cache = folded_cache_new()?.as_ptr();
    }
    Ok(guard)
}
pub fn plan_has_repeated_lateral_work_rs(
    stmt: PgRef<'_, sift_pg_sys::pg::PlannedStmt>,
    memo: PgRef<'_, crate::plan::ir::emit::CScanMemo>,
) -> Result<bool, SiftError> {
    let rtable = stmt.rtable();
    let mut events = Vec::new();
    stmt_walk(stmt, &mut |plan, in_nl_inner| {
        let p = plan.as_ptr();
        let (_, _, pk) = node_tags(Some(plan));
        if pk == 20 && (expressions::scan_flags(p)? & 1) != 0 {
            return Ok(PlanWalkAct::Skip);
        }
        if pk == 28 || pk == 29 {
            events.push(LateralWorkEvent { kind: 1, relid: 0 });
        } else if in_nl_inner && pk == 30 {
            events.push(LateralWorkEvent { kind: 2, relid: 0 });
        } else if matches!(pk, 17 | 18 | 19 | 25) {
            let rti = required_node::<sys::Scan>(&p)?.scanrelid();
            if let Some(rte) =
                rti.checked_sub(1).and_then(|i| rtable.get(i as usize)).and_then(|n| n.cast::<sys::RangeTblEntry>())
                && u64::from(rte.rtekind().0) == PG_RTE_RELATION
                && PgCteHost::default().rel_scannable_memo(opt_abi(Some(memo)), rte.relid())?
            {
                events.push(LateralWorkEvent { kind: 3, relid: rte.relid() });
            }
        }
        Ok(PlanWalkAct::Continue)
    })?;
    Ok(eval_repeated_lateral_work(&events))
}
pub fn tuplestore_cost_rs(
    stmt: PgRef<'_, PgNode>,
    shared_names: PgListRef<'_, core::ffi::c_char>,
) -> Result<f64, SiftError> {
    let stmt_p = stmt.as_ptr();
    let statement = required_node::<sys::PlannedStmt>(&stmt_p)?;
    let subplans = statement.subplans();
    let nsub = subplans.len();
    if nsub == 0 || shared_names.is_empty() {
        return Ok(0.0);
    }
    let names: Vec<String> = shared_names.iter().map(cstr_string).collect();
    let rtable = statement.rtable();
    let mut readers = vec![0i32; nsub];
    stmt_walk(stmt, &mut |plan, _| {
        if let Some(scan) = typed::<sys::CteScan>(Some(plan))
            && let Some(reader) = (scan.cte_plan_id() as usize).checked_sub(1).and_then(|i| readers.get_mut(i))
            && let Some(index) = scan.scan().scanrelid().checked_sub(1)
            && let Some(entry) = rtable.get(index as usize).and_then(|n| n.cast::<sys::RangeTblEntry>())
            && let Some(name) = entry.ctename()
        {
            let name = name.to_string_lossy();
            *reader += names.iter().filter(|n| n.as_str() == name).count() as i32;
        }
        Ok(PlanWalkAct::Continue)
    })?;
    let mut subs = Vec::with_capacity(nsub);
    for (i, &rc) in readers.iter().enumerate() {
        let plan = subplans.get(i).and_then(|n| n.cast::<sys::Plan>());
        subs.push(TuplestoreSubplanCostInput {
            plan_rows: plan.map_or(0.0, |p| p.plan_rows()),
            plan_width: plan.map_or(0, |p| p.plan_width()),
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
        let state = memo.as_ptr().cast::<crate::plan::ir::emit::CScanMemo>();
        unsafe {
            if (*state).ctes.is_null() {
                host_pg::cte_memo_tables(memo)?;
            }
            let state = &mut *state;
            state.with_queries = p_lappend(borrow_node(state.with_queries), q).map(PgRefOpt::as_ptr)?;
        }
        for cte in required::<sys::Query>(q)?.cte_list().of::<sys::CommonTableExpr>() {
            let name = cte.ctename().ok_or_else(|| SiftError::invariant("missing CTE name"))?;
            run::register_cte_name(memo, q, name, cte)?;
        }
        Ok(())
    }
    fn cte_memo_enter(
        &mut self,
        memo: NodeOpt<'pg>,
        owner: NodeOpt<'pg>,
        cte: NodeOpt<'pg>,
    ) -> Result<(NodeOpt<'pg>, bool), SiftError> {
        let entered = host_pg::cte_read_enter(memo, owner, cte)?;
        Ok((unsafe { borrow_node(entered.read) }, entered.found))
    }
    fn cte_memo_read_snap(&self, read: NodeOpt<'pg>) -> ScanCteReadSnap<NodeOpt<'pg>> {
        unsafe {
            let Some(entry) = read.as_ptr().cast::<super::fields::CteRead>().as_ref() else {
                return ScanCteReadSnap::default();
            };
            ScanCteReadSnap {
                ptr: read,
                scannable: entry.scannable,
                mat_agg_producer: entry.mat_agg_producer,
                inlined: entry.inlined,
                raises_below: entry.raises_below,
                raises: entry.raises,
                copies: entry.copies,
                expanded_copies: entry.expanded_copies,
                deps: PgRef::from_raw(entry.deps),
            }
        }
    }
    fn cte_memo_lookup(
        &self,
        memo: NodeOpt<'pg>,
        owner: NodeOpt<'pg>,
        name: &str,
    ) -> Option<(NodeOpt<'pg>, bool, NodeOpt<'pg>)> {
        crate::plan::scope::pg_leaf::scope_pg_call(None, || {
            let Some(found) = with_cstr(name, |s| run::lookup_cte_name(memo, owner, s))? else {
                return Ok(None);
            };
            unsafe { Ok(Some((borrow_node(found.cte), found.recursive, borrow_node(found.read)))) }
        })
    }
    fn add_cte_copies(
        &mut self,
        body_read: NodeOpt<'pg>,
        target_read: NodeOpt<'pg>,
        copies: i32,
    ) -> Result<(), SiftError> {
        run::add_cte_copies(body_read, target_read, copies.into())?;
        Ok(())
    }
    fn add_body_copies(&mut self, body_read: NodeOpt<'pg>, src_read: NodeOpt<'pg>) -> Result<(), SiftError> {
        unsafe {
            let Some(src) = src_read.as_ptr().cast::<super::fields::CteRead>().as_ref() else { return Ok(()) };
            for entry in crate::plan::cte::leaf::node_list(borrow_node(src.body_copies)).iter().map(PgRefOpt::as_ptr) {
                let item = &*entry.cast::<run::CteCopies>();
                run::add_cte_copies(body_read, borrow_node(item.read), i64::from(item.copies))?;
            }
        }
        Ok(())
    }
    fn cte_hoist_quals(&mut self, owner: NodeOpt<'pg>, cte: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let body = child!(cte, CommonTableExpr, ctequery);
        let quals = opt_abi(typed::<sys::FromExpr>(child!(body, Query, jointree)).and_then(|v| v.quals()));
        let lp = expressions::implicit_ands(quals)?;
        let mut out = Vec::new();
        for q_node in lp.iter() {
            if node_tags(q_node).1 == NK_SUBLINK && run_sublink_hoistable(self, q_node, false, owner, cte)? {
                out.push(q_node);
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
        let deps_list = pg_list_from(deps.iter().copied())?.as_ptr().cast::<PgNode>();
        let entry = read.as_ptr().cast::<super::fields::CteRead>();
        unsafe {
            let dest = &mut *entry;
            dest.scannable = scannable;
            dest.mat_agg_producer = mat_agg_producer;
            dest.copies = copies;
            dest.raises_below = raises_below;
            dest.deps = deps_list.cast();
            let rw = walk.as_ptr().cast::<super::fields::ScanWalk>().as_ref().and_then(|w| w.rewrite.as_mut());
            let _proof_mcxt = rw.map(enter_proof_cx_rs).transpose()?;
            let cteq = child!(cte, CommonTableExpr, ctequery);
            let raises = if node_tags(cteq).1 == NK_QUERY {
                let parents = pg_list_from(outer.iter().rev().copied())?;
                let chk = resolve_values_rtes_rs(cteq, parents)?;
                let r = body_may_raise(chk)?;
                p_list_free(parents);
                r
            } else {
                checks::query_raises(cteq)? != 0
            };
            (*entry).raises = raises;
            drop(_proof_mcxt);
            host_pg::cte_mark(walk, owner, cte, read)?;
            let entry = &mut *entry;
            if !entry.inlined {
                let is_agg = typed::<sys::Query>(cteq)
                    .is_some_and(|q| q.has_aggs() || !q.group_clause().is_empty() || !q.grouping_sets().is_empty());
                entry.mat_agg_producer = (entry.scannable || entry.mat_agg_producer) && is_agg;
            }
        }
        Ok(())
    }
    fn collect_sublinks(
        &mut self,
        node: NodeOpt<'pg>,
        is_query: bool,
        is_rte: bool,
    ) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        crate::plan::cte::scope::collect_sublinks_for(node, is_query, is_rte)
    }
    fn sublink_parts(&self, sl: NodeOpt<'pg>) -> (NodeOpt<'pg>, NodeOpt<'pg>) {
        let Some(link) = typed::<sys::SubLink>(sl) else { return (None, None) };
        (opt_abi(link.subselect()), opt_abi(link.testexpr()))
    }
    fn move_reader_inline_cte(&mut self, rte: NodeOpt<'pg>, cte: NodeOpt<'pg>) -> Result<(), SiftError> {
        let entry = required::<sys::RangeTblEntry>(rte)?;
        let lvl = entry.ctelevelsup();
        let cq = required::<sys::CommonTableExpr>(cte)?.ctequery().as_ptr().cast::<PgNode>();
        if lvl > 0 {
            pg::ast_increment_levels(cq, i64::from(lvl as i32), i64::from(1))?;
        }
        crate::plan::fields::write_fields!(
            entry,
            rtekind = sys::RTEKind::RTE_SUBQUERY,
            subquery = cq.cast(),
            security_barrier = false,
            ctename = core::ptr::null_mut(),
            ctelevelsup = 0,
            self_reference = false,
            coltypes = core::ptr::null_mut(),
            coltypmods = core::ptr::null_mut(),
            colcollations = core::ptr::null_mut(),
        );
        Ok(())
    }
    fn set_query_ctes(&mut self, q: NodeOpt<'pg>, kept: &[NodeOpt<'pg>]) -> Result<(), SiftError> {
        let nl = pg_list_from(kept.iter().copied())?.as_ptr().cast::<PgNode>();
        p_list_free(child!(q, Query, cte_list));
        set_fields!(q.as_ptr(), Query, cteList = nl.cast());
        Ok(())
    }
    fn cte_targetlist_may_raise(&mut self, body: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let copy = expressions::shallow_query(body)?;
        set_fields!(copy.as_ptr(), Query, jointree = core::ptr::null_mut());
        let tlist = child!(body, Query, target_list);
        let r = checks::query_expr_raises(Some(copy), tlist)? != 0;
        pg::free(copy.as_ptr())?;
        Ok(r)
    }
    fn query_has_recursive(&self, q: NodeOpt<'pg>) -> bool {
        field!(q, Query, has_recursive)
    }
    fn rte_is_tablefunc(&self, rte: NodeOpt<'pg>) -> bool {
        read::rte_kind(crate::pg::tagged(rte).and_then(|node| node.cast())) == PG_RTE_TABLEFUNC
    }
    fn cte_read_max_steps(&self) -> u64 {
        snapshot::plan_limits().cte_steps
    }
    fn rel_scannable_memo(&mut self, memo: NodeOpt<'pg>, relid: u32) -> Result<bool, SiftError> {
        run::rel_scannable_memo(memo, relid)
    }
}
