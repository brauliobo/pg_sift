use super::plan_compile::rel_descr;
use super::spec::{OrderKey, SortSpec};
use crate::common::closed;
pub(super) use crate::consts::SAGG_P_MAX;
pub(crate) use crate::leaf::ops::{
    ps_collect_varattnos, ps_expr_type_check, ps_op_strategy, ps_pred_implied_by, sift_pg_ps_order_key,
    sift_pg_ps_shape,
};
use crate::preagg::core::abi::{
    AGG_REFUSE_DERIVED_SHAPE, AGG_REFUSE_DETACHED, AGG_REFUSE_PREDICATE, CSiftDerivedBase, CSiftRefusalCandidate,
    NO_LOCK,
};
use crate::preagg::core::host::{
    pg_env, pg_ix_info, pp_derived_base_close, pp_derived_bind, pp_f2_store_open_owner, pp_get_rel_name,
    pp_index_close, pp_index_open, pp_rel_unique_bound, pp_table_close, pp_table_open, rel_info,
    sift_derived_proj_orderable, sift_host_current_mcxt,
};
use crate::proj::am::{
    sift_r3_pg_proj_am_base_index, sift_r3_pg_proj_am_indexes, sift_r3_pg_proj_am_pick, sift_r3_pg_proj_index_advice,
};
use crate::proj::ctx_key::{sift_agg_proj_query_pred, sift_r3_rs_proj_preds_of_keys};
use crate::proj::node;
use crate::proj::sort_ios::sift_r3_rs_sort_bound_fixed;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::{BYTEAOID, NUMERICOID};
use sift_abi::{HostRel, SiftStatus};
use sift_f2_agg::scan::plan::{sort_plan_path_costs, sort_plan_store_att};
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::{
    CSiftAggProjQuery, CSiftProjColumns, CSiftProjKey, CSiftProjPred, CSiftProjSpec, SIFT_CELL_INT,
};
use sift_pg_agg_plan::plan::join::search::exports::sift_query_touches_sift;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::planning::{Planning, planning};
use sift_pg_base::pg::{PgError, entry, guard};
use sift_pg_f2_scope::preagg::proj_build::sift_proj_columns_of_store;
use sift_pg_f2_storage::storage::derived::core::sift_proj_spec_uses;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_sys::pg::{self, PlannerInfo, RangeTblEntry, RelOptInfo, set_rel_pathlist_hook_type};

unsafe extern "C-unwind" {
    fn sift_add_path(rel: *mut RelOptInfo, path: *mut pg::Path);
}
const SORT_LIMIT_GUESS: c_int = 100;
pub(super) const SORT_RESIDUAL_SEL_MIN: f64 = 1e-6;
const SORT_LOOKUP_MAX_ROWS: f64 = 10000.0;
pub(super) const SORT_RESIDUAL_MAX_ROWS: f64 = 100000.0;
const TABLE_FETCH_COST_PER_ROW: f64 = 0.08;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CPgSortShape {
    pub base_ok: bool,
    pub has_pkeys: bool,
    pub pkeys_eq_sort: bool,
    pub has_limit: bool,
    pub has_offset: bool,
    pub limit_opt_count: bool,
    pub _pad0: [u8; 2],
    pub limit_count: *mut c_void,
    pub limit_offset: *mut c_void,
    pub query_pathkeys: *mut c_void,
    pub baserestrictinfo: *mut c_void,
    pub rte_relid: u32,
    pub _pad1: u32,
    pub rows: f64,
    pub tuples: f64,
    pub allvisfrac: f64,
    pub cpu_op_cost: f64,
    pub cpu_tup_cost: f64,
    pub pages: u32,
    pub proj_max_cols: u32,
    pub tablespace: u32,
    pub relid: c_int,
}
crate::scan::pg_safe_fns! {
    pub(super) store_fields(store: &sift_pg_table::types::CSiftF2Store,) -> (c_int, *const c_int, bool, *const sift_pg_table::col::api::SiftColSchema) => {
    {
        let p = ptr::from_ref(store).cast::<u8>();
        let schema = *p.add(136).cast::<*const sift_pg_table::col::api::SiftColSchema>();
        let natts = *p.add(184).cast::<c_int>();
        let att_first = *p.add(192).cast::<*const c_int>();
        let headerless = *p.add(275).cast::<bool>();
        (natts, att_first, headerless, schema)
    }
    };
}
crate::scan::pg_safe_fns! {
    refuse_proj_cand(cand: &CSiftRefusalCandidate, why: u32, relname: Option<&core::ffi::CStr>, is_shape: bool,) -> Result<(), SiftError> => {
    let relname = relname.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut());
    pg_try(|eb| {
        leaf::preaggregate::agg_arm_candidate_refused(
            core::ptr::without_provenance_mut(1usize),
            crate::common::host_arg(ptr::from_ref(cand)),
            core::ptr::with_exposed_provenance_mut(why as usize),
            relname,
            if is_shape { 1.0 } else { 0.0 },
            eb,
        )
    })
    };
}
#[inline]
const fn new_refusal_cand(indexoid: u32, amoid: u32) -> CSiftRefusalCandidate {
    CSiftRefusalCandidate { indexoid, amoid, cube_ordinal: -1, _pad0: 0, coverage: -1.0, linked_ratio: -1.0 }
}
crate::scan::pg_safe_fns! {
    /// The question that the scan asks the projection.
    pub(crate) build_sort_query(spec: &SortSpec, limit: c_int, store: &sift_pg_table::types::CSiftF2Store, preds: &[CSiftProjPred],) -> CSiftAggProjQuery => {
    let mut query: CSiftAggProjQuery = sift_pg_base::zero::FromZeros::new_zeroed();
    // SAFETY: the caller upholds it, and the planner checked the columns against the store.
    {
        let (_, att_first, _, _) = store_fields(store);
        query.limit = i64::from(limit);
        query.norder = spec.order.len() as c_int;
        query.npred = spec.keys.len() as c_int;
        for (to, key) in query.order.iter_mut().zip(&spec.order) {
            let leaf = *att_first.add(key.att as usize) as i16;
            *to = CSiftProjKey { leaf, desc: key.desc, nulls_first: key.nulls_first, notnull: key.notnull };
        }
        for (to, pred) in query.pred.iter_mut().zip(preds) {
            *to = sift_agg_proj_query_pred(pred);
        }
        let ordered = query.order[..spec.order.len()].iter().map(|key| key.leaf);
        let filtered = preds.iter().map(|pred| pred.leaf);
        let read = ordered.chain(filtered).chain(spec.stored_columns().iter().map(|column| column.leaf));
        for leaf in read {
            query.read[query.nread as usize] = leaf;
            query.nread += 1;
        }
    }
    query
    };
}
crate::scan::pg_safe_fns! {
    /// The rows that a LIMIT asks for, or a guess for one that the plan does not know yet.
    limit_rows(root: PgRef<'_, PlannerInfo>) -> Result<i32, SiftError> => {
    let query = root.parse().ok_or_else(|| SiftError::invariant("missing query for LIMIT"))?;
    let estimate = |expr: Option<PgRef<'_, pg::Node>>, default: i64| -> Result<i64, SiftError> {
        let Some(expr) = expr else { return Ok(default) };
        let value = { PgRef::from_raw(guard(|| pg::estimate_expression_value(root.as_ptr(), expr.as_ptr()))?) };
        Ok(value.and_then(|v| v.cast::<pg::Const>()).and_then(|v| v.value()).map_or(default, |v| v as i64))
    };
    let count = estimate(query.limit_count(), i64::from(SORT_LIMIT_GUESS))?;
    let offset = estimate(query.limit_offset(), 0)?;
    Ok(sift_f2_agg::proj::limit_rows(count, offset))
    };
}
crate::scan::pg_safe_fns! {
    limit_ok(root: PgRef<'_, PlannerInfo>, sh: &CPgSortShape) -> Result<bool, SiftError> => {
    if !sh.has_limit || !sh.limit_opt_count {
        return Ok(false);
    }
    {
        if !sift_r3_rs_sort_bound_fixed(sh.limit_count.cast::<sift_abi::PgNode>().as_ref())?
            || !sift_r3_rs_sort_bound_fixed(sh.limit_offset.cast::<sift_abi::PgNode>().as_ref())?
        {
            return Ok(false);
        }
        Ok(limit_rows(root)? > 0)
    }
    };
}
crate::scan::pg_safe_fns! {
    shape_ok(root: PgRef<'_, PlannerInfo>, rel: &sift_abi::HostRel, rte: Option<&mut sift_abi::PgNode>,) -> Result<Option<CPgSortShape>, SiftError> => {
    let rte = rte.map_or(ptr::null_mut(), ptr::from_mut);
    {
        let sh = sift_pg_ps_shape(root.as_ptr().cast(), rel.as_ptr(), rte);
        if !sh.base_ok {
            return Ok(None);
        }
        if !sh.has_pkeys && !sh.has_limit && !sh.has_offset {
            return Ok(Some(sh));
        }
        let lim_ok = limit_ok(root, &sh)?;
        let ordered = sh.has_pkeys && sh.pkeys_eq_sort && (lim_ok || !sh.has_limit);
        let ulim = !sh.has_pkeys && lim_ok;
        Ok((ordered || ulim).then_some(sh))
    }
    };
}
pub(super) struct SortPlanCtx<'p> {
    pub(super) root: PgRef<'p, PlannerInfo>,
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) sh: CPgSortShape,
    pub(super) ix: *mut c_void,
    pub(super) ix_oid: u32,
    pub(super) ix_keys: *const c_int,
    pub(super) ix_ncols: c_int,
    pub(super) derived: *mut c_void,
    pub(super) heap: *mut HostRel,
    pub(super) binding: CSiftDerivedBase,
    pub(super) derived_spec: CSiftProjSpec,
    pub(super) kept: Vec<bool>,
    pub(super) owner: *mut c_void,
    pub(super) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(super) cols: CSiftProjColumns,
    pub(super) spec: SortSpec,
    pub(super) limit: c_int,
    pub(super) read_rows: f64,
    pub(super) base_rows: f64,
}
impl SortPlanCtx<'_> {
    pub(super) fn store_att(&self, attno: i16) -> c_int {
        // SAFETY: `self.store` is open and `self.ix_keys` holds `self.ix_ncols` keys when `self.ix` is non-null.
        let (natts, keys) = unsafe {
            let (natts, _, _, _) = store_fields(&*self.store);
            let keys = if self.ix.is_null() { &[][..] } else { opt_slice(self.ix_keys, self.ix_ncols.max(0) as usize) };
            (natts, keys)
        };
        sort_plan_store_att(self.ix.is_null(), natts, keys, attno)
    }
    fn add_order(&mut self, pk: &sift_abi::PgNode) -> Result<bool, SiftError> {
        unsafe {
            let Some(ok) =
                sift_pg_ps_order_key(self.root.as_ptr().cast(), self.rel.cast(), self.heap, ptr::from_ref(pk).cast())?
            else {
                return Ok(false);
            };
            let att = self.store_att(ok.att);
            let (_, att_first, headerless, _) = store_fields(&*self.store);
            let leaf = if att > 0 { *att_first.add(att as usize) } else { -1 };
            let ord_ok = sift_derived_proj_orderable(ok.ty, ok.coll);
            if leaf < 0 || self.spec.order.len() == SAGG_P_MAX {
                return Ok(false);
            }
            let col = &*self.cols.col.add(leaf as usize);
            if !col.usable
                || !ord_ok
                || (ok.ty == NUMERICOID && col.kind != SIFT_CELL_INT)
                || (ok.ty == BYTEAOID && !headerless)
                || !ok.opf_ok
            {
                return Ok(false);
            }
            self.spec.order.push(OrderKey {
                att,
                heap_att: ok.att,
                sortop: ok.sortop,
                collation: ok.coll,
                desc: ok.desc,
                nulls_first: ok.nulls_first,
                notnull: ok.notnull,
            });
            Ok(ok.sortop != 0)
        }
    }
    fn compile_on(&mut self) -> Result<bool, SiftError> {
        unsafe {
            let lookup = !self.sh.has_pkeys && !self.sh.has_limit && !self.sh.has_offset;
            let ulim = !lookup && !self.sh.has_pkeys;
            let unbounded = !self.sh.has_limit;
            if lookup && self.sh.rows > SORT_LOOKUP_MAX_ROWS {
                return Ok(false);
            }
            self.store = pp_f2_store_open_owner(self.owner.cast())?.cast();
            if self.store.is_null() {
                return Ok(false);
            }
            let cols_raw = sift_proj_columns_of_store(self.owner.cast(), self.store.cast());
            self.cols = CSiftProjColumns { n: cols_raw.n, col: cols_raw.col.cast() };
            self.limit = if unbounded { -1 } else { limit_rows(self.root)? };
            let derived = rel_info(self.derived.cast::<sift_abi::HostRel>().as_ref(), false)?.oid;
            self.spec = SortSpec::new(self.ix_oid, derived, self.sh.limit_count.cast(), self.sh.limit_offset.cast());
            self.kept.clear();
            let picked = sift_r3_pg_proj_am_pick(
                &*self.derived.cast(),
                &self.binding,
                &self.cols,
                &mut self.derived_spec,
                self.sh.tuples,
                &mut self.base_rows,
            )?;
            if !picked {
                return Ok(false);
            }
            self.kept = sift_proj_spec_uses(&self.derived_spec, &self.cols);
            for pk in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(self.sh.query_pathkeys.cast()) {
                if !self.add_order(&*pk)? {
                    return Ok(false);
                }
            }
            if !self.compile_quals()? || (ulim && self.spec.keys.is_empty()) {
                return Ok(false);
            }
            let (keys, _) = self.spec.scan_keys(None)?;
            let owner_td = rel_descr(&*self.owner.cast())?;
            let Some(preds) = sift_r3_rs_proj_preds_of_keys(
                &*self.store,
                owner_td.cast::<sift_abi::PgTupleDesc>().as_ref(),
                &keys,
                &*sift_host_current_mcxt(),
            )?
            else {
                return Ok(false);
            };
            self.spec.stored = self.compile_ios()?;
            let preds = sift_pg_base::guard::opt_slice(preds, self.spec.keys.len());
            if self.spec.stored.is_some() && self.pick_projection(preds) {
                return Ok(true);
            }
            self.spec.stored = None;
            Ok(self.pick_projection(preds))
        }
    }
    fn add_sort_path(&mut self) -> Result<(), SiftError> {
        unsafe {
            let clamp_row = |x: f64| -> f64 { if x <= 1.0 { 1.0 } else { x.round() } };
            let only_stored = self.spec.stored.is_some();
            let rows = if self.limit < 0 { self.sh.rows } else { clamp_row(f64::from(self.limit).min(self.sh.rows)) };
            let read = clamp_row(self.read_rows.min(self.sh.tuples));
            let mut fetched = 0.0f64;
            let mut spc_random = 0.0f64;
            if !self.ix.is_null() && read > 0.0 && (!only_stored || self.sh.allvisfrac < 1.0) {
                let mut a =
                    leaf::custom_scan::Min::new(self.root.as_ptr().cast(), self.rel.cast(), self.ix.cast(), read);
                pg_try(|eb| a.call(eb))?;
                fetched = a.cost0;
                spc_random = a.cost1;
            }
            let (startup, total) = sort_plan_path_costs(
                self.ix.is_null(),
                only_stored,
                self.base_rows,
                read,
                self.sh.cpu_op_cost,
                self.sh.cpu_tup_cost,
                TABLE_FETCH_COST_PER_ROW,
                fetched,
                self.sh.allvisfrac,
                spc_random,
            );
            let private = self.spec.pack()?;
            if !self.derived.is_null() && pg_env().arms_noted {
                let dri = rel_info(self.derived.cast::<sift_abi::HostRel>().as_ref(), false)?;
                let cand = new_refusal_cand(dri.oid, dri.am);
                pg_try(|eb| {
                    leaf::preaggregate::agg_arm_candidate_priced(
                        self.rel.cast(),
                        crate::common::host_arg(ptr::from_ref(&cand)),
                        total,
                        0.0,
                        eb,
                    )
                })?;
            }
            let (root, rel) = (self.root.as_ptr(), self.rel.cast::<RelOptInfo>());
            Ok(guard(|| {
                let scan = sift_pg_sys::makeNode!(CustomPath);
                (*scan).path.pathtype = pg::NodeTag::T_CustomScan;
                (*scan).path.parent = rel;
                (*scan).path.pathtarget = (*rel).reltarget;
                (*scan).path.pathkeys = (*root).query_pathkeys;
                (*scan).path.rows = rows;
                (*scan).path.startup_cost = startup;
                (*scan).path.total_cost = total;
                (*scan).methods = node::PATH.as_ptr();
                (*scan).custom_private = private;
                sift_add_path(rel, &raw mut (*scan).path);
            })?)
        }
    }
}

sift_pg_base::pg_backend_local! {
    static PREVIOUS_HOOK: Cell<set_rel_pathlist_hook_type> = const { Cell::new(None) };
}

crate::scan::pg_safe_fns! {
    /// Registers the node and offers its paths from now on. PostgreSQL refuses a second registration.
    pub install() -> Result<(), PgError> => {
    node::SCAN.register()?;
    PREVIOUS_HOOK.with(|previous| {
        // SAFETY: only the backend thread uses the hook, and a backend static checks that this is the one.
        let next = { core::mem::replace(&mut *(&raw mut pg::set_rel_pathlist_hook), Some(offer_paths)) };
        previous.set(next);
    });
    Ok(())
    };
}

unsafe extern "C-unwind" fn offer_paths(
    root: *mut PlannerInfo,
    rel: *mut RelOptInfo,
    rti: pg::Index,
    rte: *mut RangeTblEntry,
) {
    // SAFETY: the planner calls this, and the frame holds only plain values.
    unsafe {
        if let Some(previous) = PREVIOUS_HOOK.with(Cell::get) {
            previous(root, rel, rti, rte);
        }
        entry::run(ptr::null_mut(), || {
            planning(root, |plan| {
                Ok(plan
                    .given(rel)
                    .map_or(Ok(()), |rel| add_projection_paths(plan, rel, rte.cast::<sift_abi::PgNode>().as_mut()))?)
            })
        });
    }
}

fn add_projection_paths(
    plan: Planning<'_>,
    rel: PgRef<'_, RelOptInfo>,
    rte: Option<&mut sift_abi::PgNode>,
) -> Result<(), SiftError> {
    unsafe {
        let am = (*(crate::host().sift_catalog)()).proj_am;
        let has_proj = am != 0
            && rel.indexlist().of::<pg::IndexOptInfo>().any(|index| index.relam() == am && !index.hypothetical());
        let (rel, root): (*mut sift_abi::HostRelOptInfo, *mut sift_abi::HostPlannerInfo) =
            (rel.as_ptr().cast(), plan.root().as_ptr().cast());
        let shape = shape_ok(plan.root(), &*rel.cast(), rte)?;
        if !(has_proj || shape.is_some()) || !guard(|| sift_query_touches_sift(plan.root()))? {
            return Ok(());
        }
        let mut indexes = ptr::null_mut();
        if has_proj {
            indexes = sift_r3_pg_proj_am_indexes(&*rel.cast())?;
        }
        let shape = match shape {
            Some(_) if pp_rel_unique_bound(root.cast(), rel.cast())? => None,
            shape => shape,
        };
        let Some(sh) = shape else {
            if pg_env().arms_noted {
                for ix in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(indexes.cast()) {
                    let (oid, am, _, _, _) = pg_ix_info(&*ix.cast())?;
                    let cand = new_refusal_cand(oid, am);
                    let nm = pp_get_rel_name(oid)?;
                    refuse_proj_cand(
                        &cand,
                        AGG_REFUSE_DERIVED_SHAPE,
                        (!nm.is_null()).then(|| core::ffi::CStr::from_ptr(nm.cast())),
                        true,
                    )?;
                }
            }
            return Ok(());
        };
        if !indexes.is_null() {
            let heap = pp_table_open(sh.rte_relid, NO_LOCK)?;
            if heap.is_null() {
                return Ok(());
            }
            let mut ctx = SortPlanCtx {
                root: plan.root(),
                rel: rel.cast(),
                sh,
                ix: ptr::null_mut(),
                ix_oid: 0,
                ix_keys: ptr::null(),
                ix_ncols: 0,
                derived: ptr::null_mut(),
                heap: heap.cast(),
                binding: CSiftDerivedBase::default(),
                derived_spec: sift_pg_base::zero::FromZeros::new_zeroed(),
                kept: Vec::new(),
                owner: ptr::null_mut(),
                store: ptr::null_mut(),
                cols: CSiftProjColumns { n: 0, col: ptr::null() },
                spec: SortSpec::new(0, 0, ptr::null_mut(), ptr::null_mut()),
                limit: -1,
                read_rows: 0.0,
                base_rows: 0.0,
            };
            let mut loop_res: Result<(), SiftError> = Ok(());
            for ix in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(indexes.cast()) {
                let (oid, am, _, _, _) = match pg_ix_info(&*ix.cast()) {
                    Ok(info) => info,
                    Err(e) => {
                        loop_res = Err(e);
                        break;
                    }
                };
                let cand = new_refusal_cand(oid, am);
                match pp_index_open(oid, NO_LOCK) {
                    Ok(d) => ctx.derived = d.cast(),
                    Err(e) => {
                        loop_res = Err(e);
                        break;
                    }
                }
                if ctx.derived.is_null() {
                    break;
                }
                let iter_res = (|| -> Result<(), SiftError> {
                    pp_derived_bind(heap.cast(), ctx.derived.cast(), ptr::addr_of_mut!(ctx.binding).cast())?;
                    ctx.owner = ctx.binding.rel.cast();
                    ctx.ix = ptr::null_mut();
                    ctx.ix_oid = 0;
                    ctx.ix_keys = ptr::null();
                    ctx.ix_ncols = 0;
                    ctx.ix = if ctx.owner.is_null() || ctx.owner == heap.cast() {
                        ptr::null_mut()
                    } else {
                        sift_r3_pg_proj_am_base_index(&*rel.cast(), &*ctx.owner.cast())?
                    };
                    if !ctx.ix.is_null() {
                        let (mut keys, mut index) = (ptr::null_mut(), ctx.ix);
                        let (mut first, mut second, mut third, mut count) = (1u32, 0u32, 0u32, 1i32);
                        if leaf::preaggregate::indexkeys(
                            &mut keys,
                            &mut index,
                            &mut first,
                            &mut second,
                            &mut third,
                            &mut count,
                            ptr::null_mut(),
                        ) == SiftStatus::Ok
                        {
                            ctx.ix_oid = first;
                            ctx.ix_keys = keys.cast();
                            ctx.ix_ncols = count;
                        }
                    }
                    let dri = rel_info(ctx.derived.cast::<sift_abi::HostRel>().as_ref(), false)?;
                    if ctx.owner.is_null() {
                        refuse_proj_cand(
                            &cand,
                            AGG_REFUSE_DETACHED,
                            (!dri.relname.is_null()).then(|| core::ffi::CStr::from_ptr(dri.relname)),
                            false,
                        )?;
                    } else if ctx.owner != heap.cast() && ctx.ix.is_null() {
                        refuse_proj_cand(
                            &cand,
                            AGG_REFUSE_PREDICATE,
                            (!dri.relname.is_null()).then(|| core::ffi::CStr::from_ptr(dri.relname)),
                            false,
                        )?;
                    } else if ctx.compile_on()? {
                        ctx.add_sort_path()?;
                    } else {
                        refuse_proj_cand(
                            &cand,
                            AGG_REFUSE_DERIVED_SHAPE,
                            (!dri.relname.is_null()).then(|| core::ffi::CStr::from_ptr(dri.relname)),
                            true,
                        )?;
                    }
                    Ok(())
                })();
                let base = pp_derived_base_close(ptr::addr_of_mut!(ctx.binding).cast(), heap.cast());
                let iter_res = closed(closed(iter_res, base), pp_index_close(&*ctx.derived.cast::<HostRel>(), NO_LOCK));
                if let Err(e) = iter_res {
                    loop_res = Err(e);
                    break;
                }
            }
            closed(loop_res, pp_table_close(&*heap, NO_LOCK))?;
        }
        if !node::offered(&*rel.cast()) {
            sift_r3_pg_proj_index_advice(&mut *root.cast(), &*rel.cast(), sh.rte_relid)?;
        }
        Ok(())
    }
}
