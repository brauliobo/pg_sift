use crate::ile::bounds::Facts;
use crate::ile::pg::list_append;
use crate::pg::{NodeOpt, PlanRelOpt};
use crate::plan::cte::cols_api;
use crate::plan::host::client::{fd_addr, struct_size};
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::copy_string;
use crate::plan::host::{invoke, pg};
use crate::plan::pb::backend::run::*;
use crate::plan::tail::plan::place_date_shift_keys;
use core::ffi::CStr;
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_agg_exec::bounds::Range;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::externs::{cstring_to_text_with_len, sift_rs_own, tuplestore_putvalues};
use sift_pg_base::guard::call_host;
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::{exprs, guard, pg_try_call};
use sift_pg_sys::pg::{PlannedStmt, get_am_name, pnstrdup};
unsafe extern "C" {
    fn sift_ap_refusal_notice(
        slug: *const core::ffi::c_char,
        reason: *const core::ffi::c_char,
        reason_len: i32,
        arm: *const core::ffi::c_char,
        arm_len: i32,
        action: *const core::ffi::c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    safe fn sift_ap_define_refusal_gucs(err: &mut SiftErrBuf) -> SiftStatus;
    fn sift_ap_card_ensure_col(stats: *mut core::ffi::c_void, column: u32, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ap_qual_sel(
        stmt: *const core::ffi::c_void,
        qual: *mut core::ffi::c_void,
        relid: u32,
        rti: u32,
        selectivity: &mut f64,
        tuples: &mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
pub(crate) struct WhyRow<'a> {
    pub(crate) store: *mut PgNode,
    pub(crate) desc: *mut PgNode,
    pub(crate) name: &'a str,
    pub(crate) slug: Option<&'a CStr>,
    pub(crate) reason: Option<&'a str>,
    pub(crate) action: Option<&'a CStr>,
    pub(crate) candidate: Option<&'a CStr>,
    pub(crate) used: bool,
    pub(crate) cost_col: i64,
    pub(crate) index_col: i64,
    pub(crate) scan: f64,
    pub(crate) normal: f64,
}
/// The tuplestore that a set-returning function fills, and the descriptor of its rows.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ResultRows {
    store: *mut PgNode,
    desc: *mut PgNode,
}
impl ResultRows {
    fn put(self, values: &[usize], nulls: &[bool]) -> Result<(), SiftError> {
        let (values, nulls) = (values.as_ptr().cast_mut(), nulls.as_ptr().cast_mut());
        // SAFETY: the arrays have a cell for every column of the descriptor.
        unsafe { pg_try_call(|| tuplestore_putvalues(self.store.cast(), self.desc.cast(), values.cast(), nulls)) }
    }

    pub(crate) fn add_refusal(self, row: crate::plan::ir::shape_refuse::RefusalCRow) -> Result<(), SiftError> {
        let category = if row.limit { c"limit" } else { c"semantic" };
        let values = [static_text(row.slug)?, static_text(category)?, static_text(row.text)?, static_text(row.action)?];
        self.put(&values, &[false; 4])
    }
}
fn static_text(text: &CStr) -> Result<usize, SiftError> {
    sized_text(text.to_bytes())
}
fn sized_text(text: impl AsRef<[u8]>) -> Result<usize, SiftError> {
    let text = text.as_ref();
    // SAFETY: `text` holds `text.len()` bytes.
    let text = unsafe { pg_try_call(|| cstring_to_text_with_len(text.as_ptr().cast(), text.len() as i32)) }?;
    Ok(text as usize)
}
impl WhyRow<'_> {
    pub(crate) fn execute(self) -> Result<(), SiftError> {
        let (cost, index) = (self.cost_col as usize, self.index_col);
        let planned = cost > 4 && self.action.is_some();
        let mut values = [0usize; 8];
        let mut nulls = [false, false, self.slug.is_none(), self.reason.is_none(), !planned, true, true, true];
        values[0] = sized_text(self.name)?;
        values[1] = usize::from(self.used);
        if let Some(slug) = self.slug {
            values[2] = static_text(slug)?;
        }
        if let Some(reason) = self.reason {
            values[3] = sized_text(reason)?;
        }
        if let Some(action) = self.action.filter(|_| planned) {
            values[4] = static_text(action)?;
        }
        if self.scan > 0.0 && self.scan.is_finite() {
            (values[cost], nulls[cost]) = (self.scan.to_bits() as usize, false);
        }
        if self.normal >= 0.0 {
            (values[cost + 1], nulls[cost + 1]) = (self.normal.to_bits() as usize, false);
        }
        if let (Some(candidate), Ok(idx)) = (self.candidate, usize::try_from(index)) {
            values[idx] = static_text(candidate)?;
            nulls[idx] = false;
        }
        ResultRows { store: self.store, desc: self.desc }.put(&values, &nulls)
    }
}
pub(crate) struct RefusalNote {
    pub(crate) context: *mut sift_abi::HostMemCtx,
    pub(crate) list: *mut sift_abi::PgList,
    pub(crate) name: *const core::ffi::c_char,
    pub(crate) slug: *const core::ffi::c_char,
    pub(crate) reason: *const core::ffi::c_char,
    pub(crate) candidate: *const core::ffi::c_char,
    pub(crate) name_len: u64,
    pub(crate) reason_len: u64,
    pub(crate) oid: u64,
    pub(crate) am: u64,
    pub(crate) ordinal: i64,
    pub(crate) scan: f64,
    pub(crate) normal: f64,
    pub(crate) coverage: f64,
    pub(crate) linked_ratio: f64,
}
impl RefusalNote {
    pub(crate) fn execute(self) -> Result<*mut PgNode, SiftError> {
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(self.context.cast()) };
        let nt = pg::alloc_zero(struct_size(SZ_SIFTREFUSALNOTE))?;
        let (arm, rsn) = unsafe {
            pg_try_call(|| {
                (
                    pnstrdup(self.name, self.name_len as usize).cast::<PgNode>(),
                    pnstrdup(self.reason, self.reason_len as usize).cast::<PgNode>(),
                )
            })
        }?;
        let cand = crate::plan::pb::pg_pstrdup_c(self.candidate)?;
        let (coid, cam) = (self.oid, self.am);
        let copy_name = |oid, lookup| -> Result<*mut PgNode, SiftError> {
            if oid == 0 {
                return Ok(core::ptr::null_mut());
            }
            let name = invoke::ptr_u32(lookup, oid)?;
            if name.is_null() { Ok(core::ptr::null_mut()) } else { Ok(copy_string(name)?) }
        };
        let cname = copy_name(coid, get_rel_name as *mut PgNode)?;
        let cam_n = copy_name(cam, get_am_name as *mut PgNode)?;
        fd_set_ptr(nt, FD_SIFTREFUSALNOTE_ARM, arm);
        fd_set_ptr(nt, FD_SIFTREFUSALNOTE_SLUG, self.slug.cast_mut());
        fd_set_ptr(nt, FD_SIFTREFUSALNOTE_REASON, rsn);
        fd_set_ptr(nt, FD_SIFTREFUSALNOTE_CANDIDATE, cand);
        fd_set(nt, FD_SIFTREFUSALNOTE_CANDIDATE_OID, coid);
        fd_set_ptr(nt, FD_SIFTREFUSALNOTE_CANDIDATE_NAME, cname);
        fd_set_ptr(nt, FD_SIFTREFUSALNOTE_CANDIDATE_AM, cam_n);
        fd_set(nt, FD_SIFTREFUSALNOTE_CUBE_ORDINAL, self.ordinal as u64);
        fd_set(nt, FD_SIFTREFUSALNOTE_SCAN_COST, self.scan.to_bits());
        fd_set(nt, FD_SIFTREFUSALNOTE_NORMAL_COST, self.normal.to_bits());
        fd_set(nt, FD_SIFTREFUSALNOTE_COVERAGE, self.coverage.to_bits());
        fd_set(nt, FD_SIFTREFUSALNOTE_LINKED_RATIO, self.linked_ratio.to_bits());
        let lst = pg::append(self.list.cast(), nt)?;
        Ok(lst)
    }
}
pub(crate) struct RefusalNotice {
    pub(crate) slug: *const core::ffi::c_char,
    pub(crate) reason: *const core::ffi::c_char,
    pub(crate) name: *const core::ffi::c_char,
    pub(crate) action: *const core::ffi::c_char,
    pub(crate) reason_len: u64,
    pub(crate) name_len: u64,
}
impl RefusalNotice {
    pub(crate) fn execute(self) -> Result<(), SiftError> {
        let (reason_len, name_len) = (self.reason_len as i32, self.name_len as i32);
        // SAFETY: the texts live for the call, and the sized ones hold their lengths.
        unsafe {
            host_result!(sift_ap_refusal_notice(self.slug, self.reason, reason_len, self.name, name_len, self.action))
        }
    }
}
pub(crate) fn scope_context(previous: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_xact_touch();
        })
    }?;
    let g0 = crate::plan::host::snapshot::planner_settings();
    let cur = g0.current_context;
    if cur != previous.cast() {
        let _ = pg::on_reset(cur.cast(), pb_cb(0), cur.cast())?;
    }
    Ok(cur.cast())
}
/// Checks that the user may read what the statement reads.
pub(crate) fn check_permissions(statement: PgRef<'_, PlannedStmt>) -> Result<(), SiftError> {
    // SAFETY: the lists are those of a complete statement.
    guard(|| unsafe {
        let statement = statement.as_ptr();
        ExecCheckPermissions((*statement).rtable.cast(), (*statement).permInfos.cast(), true)
    })?;
    Ok(())
}
/// Starts the result of a function that returns the refusals.
pub(crate) fn begin_explain(fcinfo: &sift_abi::HostCallInfo) -> Result<ResultRows, SiftError> {
    let (store, desc) = start_result(fcinfo, |_| (&[25; 4], 3))?;
    Ok(ResultRows { store, desc })
}
pub(crate) fn note_candidate(note: *mut PgNode) -> Result<(*mut PgNode, u32), SiftError> {
    let sl = fd_ptr(note, FD_SIFTREFUSALNOTE_SLUG);
    let co = fd_get(note, FD_SIFTREFUSALNOTE_CANDIDATE_OID);
    Ok((sl, co as u32))
}
/// Deletes the cache context that the slot owns and empties the slot.
pub(crate) fn clear_memo(slot: &mut [u8]) -> Result<(), SiftError> {
    let (context, _) = crate::plan::pb::backend::query::node_fields::memo_slot(slot.as_mut_ptr().cast());
    unsafe {
        pg_try_call(|| {
            sift_cache_delete_context(context.cast());
        })
    }?;
    slot.fill(0);
    Ok(())
}
pub(crate) fn materialize_scope(
    all: *mut sift_abi::PgNode,
    vw: &ScopeDecl,
    columns: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    use crate::plan::pb::pg_pstrdup;
    let sp = pg::alloc_zero(struct_size(SZ_SIFTSCOPESPEC))?;
    let kn = pg_pstrdup(&vw.key_name)?.cast::<sift_abi::PgNode>();
    let fk = pg_pstrdup(&vw.fk)?.cast::<sift_abi::PgNode>();
    let txt = pg_pstrdup(&vw.raw_text)?.cast::<sift_abi::PgNode>();
    fill_scope_rel(fd_addr(sp, FD_SIFTSCOPESPEC_REL), &vw.rel)?;
    let jn = if let Some(rel) = &vw.joined {
        let r = pg::alloc_zero(struct_size(SZ_SIFTSCOPEREL))?;
        fill_scope_rel(r, rel)?;
        r
    } else {
        core::ptr::null_mut()
    };
    let via = if let Some(rel) = &vw.via {
        let r = pg::alloc_zero(struct_size(SZ_SIFTSCOPEREL))?;
        fill_scope_rel(r, rel)?;
        r
    } else {
        core::ptr::null_mut()
    };
    fd_set_ptr(sp, FD_SIFTSCOPESPEC_KEY_NAME, kn);
    fd_set_ptr(sp, FD_SIFTSCOPESPEC_FK, fk);
    fd_set_ptr(sp, FD_SIFTSCOPESPEC_JOINED, jn);
    fd_set_ptr(sp, FD_SIFTSCOPESPEC_VIA, via);
    fd_set_ptr(sp, FD_SIFTSCOPESPEC_COLS, columns);
    fd_set(sp, FD_SIFTSCOPESPEC_MAX_MULTIPLICITY, vw.max_multiplicity.unwrap_or_default().to_bits());
    fd_set_ptr(sp, FD_SIFTSCOPESPEC_TEXT, txt);
    let n = fd_get(all, FD_SIFTSCOPESPECS_N);
    arr_rw(fd_addr(all, FD_SIFTSCOPESPECS_S), 8, n, true, (sp) as usize as u64);
    fd_set(all, FD_SIFTSCOPESPECS_N, n + 1);
    Ok(())
}
pub(crate) fn parallel_workers(
    rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    index: PgRef<'_, sift_pg_sys::pg::IndexOptInfo>,
    limit: i32,
) -> Result<i32, SiftError> {
    let p0 = fd_get(rel.as_ptr().cast(), FD_RELOPTINFO_PAGES) as u32 as f64;
    let p1 = fd_get(index.as_ptr().cast(), FD_INDEXOPTINFO_PAGES) as u32 as f64;
    Ok(unsafe {
        pg_try_call(|| {
            (compute_parallel_worker(rel.as_ptr().cast(), -1.0f64, p1.max(p0), (limit as u64) as i32)) as i64 as u64
        })
    }? as i32)
}
pub(crate) fn partial_path(
    rel: PlanRelOpt<'_>,
    serial: NodeOpt<'_>,
    workers: i32,
    rows: f64,
    startup: f64,
    total: f64,
) -> Result<(), SiftError> {
    let par = pg::make_or_copy(21, serial.as_ptr())?;
    crate::plan::host::client::fd_set(par, FD_PATH_PARALLEL_AWARE, 1);
    crate::plan::host::client::fd_set(par, FD_PATH_PARALLEL_SAFE, 1);
    crate::plan::host::client::fd_set(par, FD_PATH_PARALLEL_WORKERS, workers as u64);
    crate::plan::host::client::fd_set(par, FD_PATH_ROWS, rows.to_bits());
    crate::plan::host::client::fd_set(par, FD_PATH_STARTUP_COST, startup.to_bits());
    crate::plan::host::client::fd_set(par, FD_PATH_TOTAL_COST, total.to_bits());
    pg::add_partial_path(rel.as_ptr().cast(), par)?;
    Ok(())
}
pub fn rewrite_pass(pass: u64, query: *mut PgNode) -> Result<bool, SiftError> {
    use crate::plan::bridge::pt::PtRestHost;
    use crate::plan::pb::rules_cte;
    use sift_cost::plan_tail::{all_rewrite, shared_reduce};
    let q = query;
    let (borrowed, query) = unsafe { (PgRef::from_raw(q), PgRef::from_raw(q.cast::<sys::Query>())) };
    let changed = match pass {
        0 => u64::from(all_rewrite::run_all_sublink_rewrite(
            &PtRestHost::new(&rules_cte::all_rewrite_ext),
            q as usize as u64,
        )?),
        1 => u64::from(all_rewrite::run_having_to_where(
            &PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4])),
            q as usize as u64,
        )?),
        2 => u64::from(sift_agg_having_filter_push(query)?),
        3 => u64::from(sift_agg_distinct_key_presence(query)?),
        4 => u64::from(sift_agg_cte_lineage_rewrite(query)?),
        5 => u64::from(sift_agg_inline_laterals(borrowed)?),
        6 => u64::from(sift_agg_inline_mappings(borrowed)?),
        7 => u64::from(sift_agg_place_dimension_unnests(borrowed)?),
        8 => u64::from(sift_agg_flat_decorrelate(query)?),
        9 => u64::from(sift_agg_mark_join_unnest(borrowed, true)?),
        10 => u64::from(exists_lookup_rewrite_impl(q)?),
        11 => u64::from(sift_agg_invert_parents(query)?),
        12 => u64::from(sift_agg_left_join_partials(query)?),
        14 => u64::from(sift_agg_lateral_union(query)?),
        15 => u64::from(shared_reduce::run_shared_fact_reduce(
            &PtRestHost::new(&rules_cte::shared_reduce_ext),
            q as usize as u64,
        )?),
        16 => u64::from(sift_agg_union_partials(query)?),
        17 => u64::from(window_cut_impl(query)?),
        18 => u64::from(first_value_distinct_impl(query)?),
        19 => u64::from(sift_agg_key_push(query)?),
        20 => u64::from(crate::plan::rewrites::pk_strip::pk_strip_impl(query)?),
        22 => crate::plan::host::invoke::bool_ptr(sift_agg_distinct_semi_scope as *mut PgNode, q)?,
        99 => u64::from(sift_cte_prune_materialized_outputs(borrowed)?),
        _ => 0,
    };
    Ok(changed != 0)
}
pub(crate) fn window_target<'p>(
    list: PgListRef<'p, PgNode>,
    resno: i16,
) -> Option<sift_plan_ir::cte::window_driver::WinTleInfo<PgRef<'p, PgNode>>> {
    use sift_plan_ir::cte::window_driver::WinTleInfo;
    let te = pg::ast_tle_by_resno(list.as_ptr().cast(), i64::from(resno));
    if te.is_null() {
        return None;
    }
    Some(WinTleInfo {
        resjunk: fd_get(te, FD_TARGETENTRY_RESJUNK) != 0,
        ressortgroupref: fd_get(te, FD_TARGETENTRY_RESSORTGROUPREF) as u32,
        expr: unsafe { PgRef::from_raw(fd_ptr(te, FD_TARGETENTRY_EXPR)) }?,
    })
}
/// The aggregate plan that date keys are shifted in, and how to find and add its columns.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ShiftContext {
    pub plan: *mut PgNode,
    pub has_var: *mut PgNode,
    pub add_var: *mut PgNode,
}
pub(crate) fn shift_plan(context: &ShiftContext) -> Result<[u64; 4], SiftError> {
    let p = context.plan.cast_const();
    let rt = fd_ptr(p, FD_AGGPLAN_ROOT);
    let rl = fd_ptr(p, FD_AGGPLAN_REL);
    let out = fd_ptr(p, FD_AGGPLAN_OUT);
    let parse = fd_get(rt, FD_PLANNERINFO_PARSE);
    let pr = fd_ptr(rt, FD_PLANNERINFO_PARENT_ROOT);
    let bri = fd_get(rl, FD_RELOPTINFO_BASERESTRICTINFO);
    let oex = if !out.is_null() {
        let rtg = fd_ptr(out, FD_RELOPTINFO_RELTARGET);
        fd_get(rtg, FD_PATHTARGET_EXPRS)
    } else {
        0
    };
    Ok([parse, bri, oex, u64::from(!pr.is_null())])
}
/// The column of the date `base`, that of the `shift` added to it, and which of both the plan already has.
fn shift_columns(
    context: &ShiftContext,
    base: *mut PgNode,
    shift: *mut PgNode,
) -> Result<Option<(*mut PgNode, *mut PgNode, u64)>, SiftError> {
    let base_col = pg::alloc_zero(struct_size(SZ_SIFTAGGCOL))?;
    let shift_col = if shift.is_null() { core::ptr::null_mut() } else { pg::alloc_zero(struct_size(SZ_SIFTAGGCOL))? };
    let read = |expression, column: *mut PgNode| {
        // SAFETY: the column was just allocated and zeroed.
        cols_api::read_of_rs(context.plan, expression, false, unsafe { &mut *column.cast() })
    };
    let readable = read(base, base_col)?
        && fd_get(base_col, FD_SIFTAGGCOL_DERIVE) == 0
        && fd_get(base_col, FD_SIFTAGGCOL_TYPID) == 1082
        && (shift_col.is_null() || read(shift, shift_col)?);
    if !readable {
        return Ok(None);
    }
    let has_base = invoke::bool_ptr_ptr(context.has_var, context.plan, base)?;
    let has_shift = if shift.is_null() { 0 } else { invoke::bool_ptr_ptr(context.has_var, context.plan, shift)? };
    Ok(Some((base_col, shift_col, has_base | (has_shift << 1))))
}
pub(crate) fn place_keys(context: &ShiftContext, base: *mut PgNode, shift: *mut PgNode) -> Result<bool, SiftError> {
    let Some((base_col, shift_col, held)) = shift_columns(context, base, shift)? else {
        return Ok(false);
    };
    let spec = fd_addr(context.plan, FD_AGGPLAN_SPEC);
    // SAFETY: the spec is that of the plan, and the columns were just read.
    let placed = unsafe {
        let (Some(spec), Some(base_col)) =
            (spec.cast::<CSiftAggSpec>().as_mut(), base_col.cast::<CSiftAggCol>().as_ref())
        else {
            return Ok(false);
        };
        let shift_col = shift_col.cast::<CSiftAggCol>().as_ref();
        place_date_shift_keys(spec, base_col, held & 1 != 0, shift_col, held & 2 != 0)?
    };
    if let Some((add_base, add_shift)) = placed {
        if add_base {
            invoke::void_ptr_ptr(context.add_var, context.plan, base)?;
        }
        if add_shift {
            invoke::void_ptr_ptr(context.add_var, context.plan, shift)?;
        }
    }
    Ok(placed.is_some())
}
pub(crate) fn shift_date(base: NodeOpt<'_>, shift: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    let op = pg::lookup_operator(1082, 23, 0, c"+".as_ptr() as *mut PgNode)?;
    pg::make_op(op, 1082, 0, base.as_ptr(), shift.as_ptr(), 0, 0, 1)
}
pub(crate) fn freg_own(
    context: *mut PgNode,
    registry: *mut PgNode,
    drop_fn: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let owner = pg::context_zero(context, 16)?;
    let owned = invoke::ptr_ptr_ptr_ptr(sift_rs_own as *mut PgNode, context, registry, drop_fn)?;
    // SAFETY: the new memory holds the two pointers.
    unsafe {
        let cells = owner.cast::<*mut PgNode>();
        (*cells, *cells.add(1)) = (owned, registry);
    }
    Ok(owner)
}
pub(crate) fn card_ensure_col(stats: NodeOpt<'_>, col: u64) -> Result<(), SiftError> {
    let stats = stats.as_ptr();
    // SAFETY: `stats` is the live view of the statistics.
    unsafe { host_result!(sift_ap_card_ensure_col(stats.cast(), col as u32)) }
}
pub(crate) fn plan_qual_sel(
    stmt: Option<PgRef<'_, PlannedStmt>>,
    qual: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
    scan: u64,
    rel: u64,
) -> Result<(f64, f64), SiftError> {
    let (stmt, qual) = (stmt.as_ptr(), qual.as_ptr());
    let (mut selectivity, mut tuples) = (0.0f64, 0.0f64);
    // SAFETY: the statement and its quals are live.
    unsafe {
        host_result!(
            sift_ap_qual_sel(stmt.cast(), qual.cast(), rel as u32, scan as u32, &mut selectivity, &mut tuples,)
        )
    }?;
    Ok((selectivity, tuples))
}
pub(crate) fn record_refusal(why: u32) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| sift_stats_refusal(why as i32, -1)) }?;
    Ok(())
}
pub(crate) fn touch_transaction() -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_xact_touch();
        })
    }?;
    Ok(())
}
pub(crate) fn extra_children(plan: *const PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(unsafe { pg_try_call(|| (sift_plan_extra_children(plan.cast())).cast::<PgNode>()) }?)
}
pub(crate) fn tuple_count(store: *mut PgNode) -> Result<u64, SiftError> {
    unsafe { pg_try_call(|| tuplestore_tuple_count(store.cast()) as u64) }
}
pub(crate) fn new_specs() -> Result<*mut PgNode, SiftError> {
    pg::alloc_zero(struct_size(SZ_SIFTSCOPESPECS))
}
#[derive(Clone, Copy)]
pub(crate) enum ScopeText {
    ScopeIndex,
    ColumnIndex,
    Table,
}
pub(crate) fn scope_text(index: &sift_abi::HostRel, from: ScopeText) -> Result<Option<&core::ffi::CStr>, SiftError> {
    let raw = index.as_ptr();
    unsafe {
        let text: *const core::ffi::c_char = pg_try_call(|| match from {
            ScopeText::ScopeIndex => sift_scope_am_pairs(raw).cast(),
            ScopeText::ColumnIndex => sift_col_options_scope(raw.cast()).cast(),
            ScopeText::Table => crate::hooks::sift_table_scope_option(raw).cast(),
        })?;
        Ok((!text.is_null()).then(|| core::ffi::CStr::from_ptr(text)))
    }
}
pub(crate) fn register_cache(kind: NodeOpt<'_>) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_cache_register(kind.as_ptr().cast());
        })
    }?;
    Ok(())
}
pub(crate) fn secured(
    root: PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
) -> Result<bool, SiftError> {
    Ok(unsafe { pg_try_call(|| u64::from(rel_secured(root.as_ptr().cast(), rel.as_ptr().cast()))) }? != 0)
}
pub(crate) fn has_score(root: NodeOpt<'_>, rel: PlanRelOpt<'_>) -> Result<bool, SiftError> {
    Ok(!unsafe { pg_try_call(|| (score_exprs(root.as_ptr().cast(), rel.as_ptr().cast())).cast::<PgNode>()) }?.is_null())
}
pub(crate) fn in_date_range(
    value: *mut PgNode,
    bounds: &[i32],
    low: *mut PgNode,
    high: *mut PgNode,
) -> Result<u64, SiftError> {
    // SAFETY: the expression, the conditions and the range table belong to the query, which is live.
    let (date, facts) = unsafe {
        let [date, quals] = [value, low].map(|node| PgRef::from_raw(node.cast_const().cast()));
        (date, Facts { quals, entries: PgListRef::from_raw(high.cast_const().cast()), queries: PgListRef::NIL })
    };
    Ok(facts.has_date_in(date, Range::new(bounds[0].into(), bounds[1].into()), false)?.into())
}
pub(crate) fn append_quals(left: *mut PgNode, right: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let mut items = Vec::new();
    // SAFETY: the conditions belong to the query, which is live.
    exprs::conjuncts(unsafe { PgRef::from_raw(right.cast_const().cast()) }, &mut items);
    items.into_iter().try_fold(left, |list, item| Ok(list_append(list.cast(), item.as_ptr().cast())?.cast()))
}
pub(crate) fn refuse_init_pg() -> Result<(), SiftError> {
    call_host(|err| sift_ap_define_refusal_gucs(err))
}
