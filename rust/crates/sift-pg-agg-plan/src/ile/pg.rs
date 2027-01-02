use crate::hooks::pg_fields;
use crate::ile::native;
use crate::pg::NodeOpt;
use crate::plan::fields::Child as _;
use crate::plan::host::client;

use crate::plan::join::pg::u64_p;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_exec::abi::inline::sift_f2_granule_rows;
use sift_pg_base::pg::borrow::{PgCell, PgCells, PgIntList, PgListRef, PgOidList, PgRef, PgRefOpt};
use sift_pg_base::pg::{PgBox, guard, planner};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg as sys;
pub(crate) use sift_plan_ir::ile_pg_consts::*;
unsafe extern "C" {
    static sift_planning_without_sift_agg: bool;
}
pub use crate::pg::p2u as ptr_u64;
pub use crate::pg::u64_ptr;
#[derive(Debug)]
pub enum MutAction<'a> {
    Replace(super::key_rels::Expr<'a>),
    Recurse,
}
impl<'a> MutAction<'a> {
    pub(super) fn put(node: PgBox<'a, sys::Var>) -> Self {
        Self::Replace(Some(node.share().node()))
    }
}
pub(crate) fn tree_mutate<'a, F>(
    node: super::key_rels::Expr<'a>,
    is_query: bool,
    flags: c_int,
    f: F,
) -> Result<super::key_rels::Expr<'a>, SiftError>
where
    F: FnMut(super::key_rels::Expr<'a>) -> Result<MutAction<'a>, SiftError>,
{
    struct MutCtx<F> {
        f: F,
        err: Option<SiftError>,
    }
    unsafe extern "C-unwind" fn tramp<'a, F>(node: *mut sys::Node, ctx: *mut c_void) -> *mut sys::Node
    where
        F: FnMut(super::key_rels::Expr<'a>) -> Result<MutAction<'a>, SiftError>,
    {
        // SAFETY: `ctx` points to our live `MutCtx<F>` and `node` is a valid PG `Node` for `'a`.
        unsafe {
            let m = &mut *ctx.cast::<MutCtx<F>>();
            if m.err.is_some() || node.is_null() {
                return ptr::null_mut();
            }
            match (m.f)(PgRef::from_raw(node)) {
                Ok(MutAction::Replace(out)) => out.as_ptr(),
                Ok(MutAction::Recurse) => sys::expression_tree_mutator_impl(node, Some(tramp::<'a, F>), ctx),
                Err(e) => {
                    m.err = Some(e);
                    ptr::null_mut()
                }
            }
        }
    }
    let mut ctx = MutCtx { f, err: None };
    let ctx_ptr = (&raw mut ctx).cast::<c_void>();
    // SAFETY: `node` is valid for `'a` and PG mutators run under a single `PG_TRY`.
    unsafe {
        let out = sift_pg_base::pg::pg_try_call(|| {
            if is_query {
                sys::query_tree_mutator_impl(node.as_ptr().cast(), Some(tramp::<'a, F>), ctx_ptr, flags).cast()
            } else {
                tramp::<'a, F>(node.as_ptr(), ctx_ptr)
            }
        })?;
        if let Some(e) = ctx.err {
            return Err(e);
        }
        Ok(PgRef::from_raw(out))
    }
}
/* ---- Shared AST / List / Catalog convenience wrappers ---- */
#[inline]
pub(super) fn with_packed_bytes<T>(value: sys::Datum, read: impl FnOnce(&[u8]) -> T) -> Result<T, SiftError> {
    let raw = sys::DatumGetPointer(value);
    unsafe {
        let packed = guard(|| sys::pg_detoast_datum_packed(raw))?;
        let bytes =
            crate::guard::opt_slice(sys::VARDATA_ANY(packed.cast()).cast(), sys::VARSIZE_ANY_EXHDR(packed.cast()));
        let result = read(bytes);
        if packed != raw {
            guard(|| sys::pfree(packed.cast()))?;
        }
        Ok(result)
    }
}

pub(super) fn json_root(value: PgRef<'_, sys::Const>) -> Result<u32, SiftError> {
    let datum = value
        .value()
        .filter(|_| value.consttype() == sift_abi::pg::JSONBOID)
        .ok_or_else(|| SiftError::invariant("expected a non-null JSONB constant"))?;
    let raw = sys::DatumGetPointer(datum);
    unsafe {
        let json = guard(|| sys::pg_detoast_datum(raw))?;
        let header = (*json.cast::<sys::Jsonb>()).root.header;
        if json != raw {
            guard(|| sys::pfree(json.cast()))?;
        }
        Ok(header)
    }
}

pub(crate) use crate::pg::{list_first, list_len, list_nth, list_nth_int};
pub fn node_tag(n: super::key_rels::Expr<'_>) -> i32 {
    n.map_or(0, |n| pg_fields::tag(crate::pg::planner_node(&n.as_ptr().cast())) as i32)
}
pub(crate) use sift_pg_base::pg::exprs::type_of as expr_type;
#[inline]
pub fn children_of(n: NodeOpt<'_>, kind: c_int, flags: c_int) -> Result<sift_host::StackVec<u64, 16>, SiftError> {
    if n.is_none() {
        return Ok(sift_host::StackVec::new());
    }
    if kind == 0 {
        let mut out = sift_host::StackVec::new();
        if crate::plan::host::client::try_expr_children_fast(n.as_ptr(), false, &mut out) {
            return Ok(out);
        }
    }
    sift_pg_core::sys::crt::host_cb::with_pg_children(u64_p(n.as_ptr()), kind, flags, false, |items| {
        Ok(sift_host::StackVec::from_slice(items))
    })
}

#[inline]
pub fn pg_globals() -> Result<PgGlobals, SiftError> {
    // SAFETY: only this backend writes its settings.
    Ok(unsafe {
        PgGlobals {
            cpu_operator_cost: sys::cpu_operator_cost,
            cpu_tuple_cost: sys::cpu_tuple_cost,
            seq_page_cost: sys::seq_page_cost,
            granule_rows: f64::from(sift_f2_granule_rows()),
            enable_indexscan: sys::enable_indexscan,
            enable_bitmapscan: sys::enable_bitmapscan,
            enable_indexonlyscan: sys::enable_indexonlyscan,
            parallel_leader_participation: sys::parallel_leader_participation,
            planning_without_sift_agg: sift_planning_without_sift_agg,
            max_parallel_workers_per_gather: sys::max_parallel_workers_per_gather,
        }
    })
}
#[derive(Copy, Clone, Debug)]
pub struct PgGlobals {
    pub cpu_operator_cost: f64,
    pub cpu_tuple_cost: f64,
    pub seq_page_cost: f64,
    pub granule_rows: f64,
    pub enable_indexscan: bool,
    pub enable_bitmapscan: bool,
    pub enable_indexonlyscan: bool,
    pub parallel_leader_participation: bool,
    pub planning_without_sift_agg: bool,
    pub max_parallel_workers_per_gather: i32,
}
type Operand<'a> = PgRef<'a, sift_pg_sys::Node>;
pub(super) fn opexpr_binary(n: super::key_rels::Expr<'_>) -> Option<(Operand<'_>, Operand<'_>, u32, u32)> {
    let op = n?.cast::<sys::OpExpr>()?;
    let args = op.args();
    if args.len() != 2 {
        return None;
    }
    Some((args.get(0)?, args.get(1)?, op.opno(), op.inputcollid()))
}
pub fn make_subquery_dim_rel<'a>(
    root: PgRef<'a, sys::PlannerInfo>,
    template: super::key_rels::Rel<'_>,
    relid: u32,
    target: PgRef<'_, sys::PathTarget>,
    sub: super::key_rels::Root<'_>,
) -> Result<super::key_rels::Rel<'a>, SiftError> {
    planner::cost_target(root, target)?;
    let target = target.as_ptr().cast::<PgNode>();
    let relation = native::make_ptr(
        8,
        6,
        template.as_ptr(),
        u64::from(relid),
        1,
        target,
        sub.as_ptr().cast(),
        0,
        core::ptr::null_mut(),
    )?;
    unsafe { planner::live(relation) }
}
#[inline]
pub fn index_opt_keys<'a>(ptr: u64, len: usize) -> &'a [i32] {
    unsafe { crate::guard::opt_slice(u64_ptr::<i32>(ptr), len) }
}
pub use crate::plan::consts::TAG_LIST_INT as TAG_LIST;
pub use crate::plan::consts::TAG_SUBLINK_INT as TAG_SUBLINK;

/// A private copy of `node` to write, when it is a column.
pub(super) fn own_column<'a>(node: super::key_rels::Expr<'a>) -> Result<Option<PgBox<'a, sys::Var>>, SiftError> {
    node.and_then(PgRef::cast::<sys::Var>).map(PgBox::copy_of).transpose()
}
/// Points a column at another relation, attribute or query level, and drops its nulling joins.
pub(super) fn remap_var(var: &mut sys::Var, relation: Option<u32>, attribute: Option<i16>, level: Option<u32>) {
    if let Some(id) = relation {
        var.varno = id as c_int;
        var.varnosyn = id;
    }
    if let Some(id) = attribute {
        var.varattno = id;
        var.varattnosyn = id;
    }
    if let Some(level) = level {
        var.varlevelsup = level;
    }
    var.varnullingrels = ptr::null_mut();
}
pub(super) fn reset_subquery(rte: &mut sys::RangeTblEntry) {
    rte.rtekind = sys::RTEKind::RTE_SUBQUERY;
    rte.relid = 0;
    rte.perminfoindex = 0;
    rte.subquery = ptr::null_mut();
    rte.lateral = false;
}
pub fn list_nth_oid(l: PgOidList<'_>, idx: i32) -> u32 {
    client::list_oid(crate::pg::planner_oids(&(l.as_ptr() as *mut sift_abi::PgNode)), i64::from(idx)) as u32
}
#[inline]
pub(super) fn host_root(r: super::key_rels::Root<'_>) -> crate::pg::PlanRootOpt<'_> {
    // SAFETY: `PlannerInfo` and `HostPlannerInfo` refer to the same live PostgreSQL planner state.
    unsafe { PgRef::from_raw(r.as_ptr().cast()) }
}
#[inline]
pub(super) fn range_ref_expr<'a>(rti: u32) -> Result<super::key_rels::Expr<'a>, SiftError> {
    // SAFETY: `range_ref` allocates a live `RangeTblRef` in the current planner context.
    Ok(unsafe { PgRef::from_raw(planner::range_ref(rti)?.cast()) })
}
pub fn list_copy<C: PgCell>(l: PgCells<'_, C>) -> Result<PgCells<'_, C>, SiftError> {
    let copy = native::copy_list_ptr(l.node_opt())?;
    Ok(unsafe { PgCells::from_raw(copy.cast()) })
}

pub(crate) use sift_pg_base::pg::exprs::equal as nodes_equal;
pub fn get_base_type(oid: u32) -> Result<u32, SiftError> {
    Ok(native_ast::base_type(u32::from(oid))? as u32)
}
pub(crate) use crate::plan::pb::pg_lappend_ref as list_append;
pub fn list_append_int(l: PgIntList<'_>, v: i32) -> Result<PgIntList<'_>, SiftError> {
    let next = native::append_int_ptr(l.node_opt(), v as i64 as u64)?;
    Ok(unsafe { PgIntList::from_raw(next.cast()) })
}
pub fn list_concat<'a>(
    a: PgListRef<'a, sys::Node>,
    b: PgListRef<'_, sys::Node>,
) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    let list = native::concat_ptr(a.as_ptr().cast(), b.as_ptr().cast())?;
    Ok(unsafe { PgListRef::from_raw(list.cast()) })
}
pub(super) fn set_join_quals(query: PgRef<'_, sys::Query>, quals: super::key_rels::Expr<'_>) -> Result<(), SiftError> {
    let tree = query.jointree().ok_or_else(|| SiftError::invariant("missing join tree"))?;
    crate::plan::fields::write_fields!(tree, quals = quals.as_ptr().cast());
    Ok(())
}
pub const TAG_VAR: i32 = sift_pg_base::abi::consts::TAG_VAR_WORD as i32;
pub const TAG_CONST: i32 = sift_pg_base::abi::consts::TAG_CONST_WORD as i32;
pub const TAG_PARAM: i32 = sift_pg_base::abi::consts::TAG_PARAM_WORD as i32;
pub const TAG_OPEXPR: i32 = sift_pg_base::abi::consts::TAG_OPEXPR_WORD as i32;
pub const TAG_FUNCEXPR: i32 = sift_pg_base::abi::consts::TAG_FUNCEXPR_WORD as i32;
pub const TAG_BOOLEXPR: i32 = sift_pg_base::abi::consts::TAG_BOOLEXPR_WORD as i32;
pub const TAG_NULLTEST: i32 = sift_pg_base::abi::consts::TAG_NULLTEST_WORD as i32;
pub const TAG_AGGREF: i32 = sift_pg_base::abi::consts::TAG_AGGREF_WORD as i32;
pub const TAG_COALESCE: i32 = sift_pg_base::abi::consts::TAG_COALESCE_WORD as i32;
pub fn add_named_target<'a>(
    targets: &mut PgListRef<'a, sys::Node>,
    expr: super::key_rels::Expr<'_>,
    name: &str,
) -> Result<PgRef<'a, sys::TargetEntry>, SiftError> {
    let name = guard(|| unsafe { sys::pnstrdup(name.as_ptr().cast(), name.len()) })?;
    let te = crate::plan::bridge::pg::tlist_add(
        targets,
        ptr_u64(expr.as_ptr()),
        unsafe { PgRef::from_raw(name.cast()) },
        false,
    )?;
    crate::pg::tagged(te)
        .and_then(PgRef::cast)
        .ok_or_else(|| SiftError::invariant("target list append returns a target entry"))
}
