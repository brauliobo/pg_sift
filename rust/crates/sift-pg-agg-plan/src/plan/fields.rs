use crate::pg::NodeOpt;
use sift_pg_base::pg::borrow::{PgCell, PgCells, PgRef, PgRefOpt, PgSet};
use sift_pg_base::pg::nodes::PgNodeType;

macro_rules! pg_safe_fns {
    ($($(#[$meta:meta])* $vis:vis fn $name:ident$(<$($lt:lifetime),* $(,)? $($g:ident $(: $bound:path)?),*>)?($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $body:expr;)*) => {$(
        $(#[$meta])*
        #[inline]
        #[allow(unused_unsafe, unused_braces)]
        $vis fn $name$(<$($lt,)* $($g $(: $bound)?),*>)?($($arg: $ty),*) $(-> $ret)? {
            unsafe { $body }
        }
    )*};
}
pub(crate) use pg_safe_fns;

macro_rules! pg_safe_methods {
    ($($(#[$meta:meta])* $vis:vis fn $name:ident(&$self:ident $(, $arg:ident: $ty:ty)* $(,)?) $(-> $ret:ty)? => $body:expr;)*) => {$(
        $(#[$meta])*
        #[inline]
        #[allow(unused_unsafe, unused_braces)]
        $vis fn $name(&$self $(, $arg: $ty)*) $(-> $ret)? {
            unsafe { $body }
        }
    )*};
}
pub(crate) use pg_safe_methods;

pub(crate) fn typed<T: PgNodeType>(node: NodeOpt<'_>) -> Option<PgRef<'_, T>> {
    crate::pg::tagged(node)?.cast()
}

pg_safe_fns! {
    pub(crate) fn list_node<C: PgCell>(list: PgCells<'_, C>) -> NodeOpt<'_> => PgRef::from_raw(list.as_ptr().cast());
    pub(crate) fn set_node(set: PgSet<'_>) -> NodeOpt<'_> => PgRef::from_raw(set.as_ptr().cast());
    pub(crate) fn group_expressions(rte: NodeOpt<'_>) -> NodeOpt<'_> => {
        let entry = typed::<sift_pg_sys::pg::RangeTblEntry>(rte)?;
        PgRef::from_raw(sift_pg_sys::version::group_expressions(entry.as_ptr()).cast())
    };
    pub(crate) fn has_group_rte(query: PgRef<'_, sift_pg_sys::pg::Query>) -> bool =>
        sift_pg_sys::version::has_group_rte(query.as_ptr());
    pub(crate) fn arraycoerce_arg(expr: NodeOpt<'_>) -> NodeOpt<'_> => {
        let expr = expr?;
        if crate::plan::cte::leaf::node_tags(Some(expr)).1 != crate::plan::cte::leaf::NK_ACOERCE {
            return None;
        }
        PgRef::from_raw(sift_pg_sys::pg_arraycoerce_arg(expr.as_ptr().cast()).cast())
    };
    pub(crate) fn window_has_offsets(plan: PgRef<'_, sift_pg_sys::pg::Plan>) -> bool => {
        let p = plan.as_ptr().cast();
        crate::plan::host::client::node_tags(p, false).2 == 11
            && (!sift_pg_sys::pg_window_agg_start(p.cast()).is_null()
                || !sift_pg_sys::pg_window_agg_end(p.cast()).is_null())
    };
    pub(crate) fn bitmap_plans(plan: PgRef<'_, sift_pg_sys::pg::Plan>) -> NodeOpt<'_> => {
        let p = plan.as_ptr().cast();
        let list = match crate::plan::host::client::node_tags(p, false).2 {
            23 => sift_pg_sys::pg_bitmap_and_plans(p.cast()),
            24 => sift_pg_sys::pg_bitmap_or_plans(p.cast()),
            _ => return None,
        };
        PgRef::from_raw(list.cast())
    };
    pub(crate) fn param_id(item: PgRef<'_, sift_pg_sys::pg::Node>) -> i32 =>
        (*item.as_ptr().cast::<CPlannerParamItem>()).param_id;
    pub(crate) fn attr_map_attnums<'pg>(node: NodeOpt<'_>) -> Option<PgRef<'pg, i16>> =>
        PgRef::from_raw(sift_pg_sys::version::attr_map_attnums(node?.as_ptr().cast()));
    pub(crate) fn group_having_qual<'pg>(extra: NodeOpt<'pg>) -> Option<PgRef<'pg, sift_pg_sys::Node>> =>
        PgRef::from_raw((*extra?.as_ptr().cast::<CGroupPathExtraData>()).having_qual.cast());
    pub(crate) fn index_clause_rinfo<'pg>(clause: PgRef<'pg, sift_pg_sys::pg::Node>) -> NodeOpt<'pg> =>
        PgRef::from_raw((*clause.as_ptr().cast::<CIndexClause>()).rinfo);
    pub(crate) fn cte_scan_planstate<'pg>(state: NodeOpt<'pg>) -> NodeOpt<'pg> =>
        PgRef::from_raw((*state?.as_ptr().cast::<CCteScanState>()).cteplanstate.cast());
    pub(crate) fn append_state_fields(state: NodeOpt<'_>) -> [u64; 4] => {
        let Some(state) = state else { return [0; 4] };
        let s = &*state.as_ptr().cast::<CAppendState>();
        [s.as_nplans as i64 as u64, u64::from(s.as_syncdone), s.as_pstate as u64, s.appendplans as u64]
    };
    pub(crate) fn agg_state_set_tmpcontext(state: NodeOpt<'_>, ctx: NodeOpt<'_>) => {
        if let Some(state) = state {
            (*state.as_ptr().cast::<CAggStatePrefix>()).tmpcontext = ctx.as_ptr().cast();
        }
    };
    pub(crate) fn json_behavior_expr<'pg>(behavior: NodeOpt<'pg>) -> NodeOpt<'pg> =>
        PgRef::from_raw(sift_pg_sys::version::json_behavior_expr(behavior?.as_ptr().cast()).cast());
    pub(crate) fn set_json_behavior_expr(behavior: NodeOpt<'_>, expr: NodeOpt<'_>) => {
        if let Some(behavior) = behavior {
            sift_pg_sys::version::set_json_behavior_expr(behavior.as_ptr().cast(), expr.as_ptr().cast());
        }
    };
    pub(crate) fn bitmap_plan_array<'pg>(state: NodeOpt<'pg>) -> (NodeOpt<'pg>, u64) => {
        let Some(state) = state else { return (None, 0) };
        let s = &*state.as_ptr().cast::<CBitmapPlansState>();
        (PgRef::from_raw(s.bitmapplans.cast()), s.nplans as i64 as u64)
    };
    pub(crate) fn set_group_expressions(entry: PgRef<'_, sift_pg_sys::pg::RangeTblEntry>, exprs: NodeOpt<'_>) =>
        sift_pg_sys::version::set_group_expressions(entry.as_ptr(), exprs.as_ptr().cast());
    pub(crate) fn set_has_group_rte(query: PgRef<'_, sift_pg_sys::pg::Query>, value: bool) =>
        sift_pg_sys::version::set_has_group_rte(query.as_ptr(), value);
}

pub(crate) trait Child<'pg> {
    fn node_opt(self) -> NodeOpt<'pg>;
}

impl<'pg, T> Child<'pg> for Option<PgRef<'pg, T>> {
    fn node_opt(self) -> NodeOpt<'pg> {
        crate::pg::opt_abi(self)
    }
}

impl<'pg, C: PgCell> Child<'pg> for PgCells<'pg, C> {
    fn node_opt(self) -> NodeOpt<'pg> {
        list_node(self)
    }
}

impl<'pg> Child<'pg> for PgSet<'pg> {
    fn node_opt(self) -> NodeOpt<'pg> {
        set_node(self)
    }
}

macro_rules! child {
    (&$node:expr, $ty:ident, $field:ident) => {
        $crate::pg::planner_node::<sift_pg_sys::pg::$ty>(&$node)
            .and_then(|n| $crate::plan::fields::Child::node_opt(n.$field()))
    };
    ($node:expr, $ty:ident, $field:ident) => {
        $crate::plan::fields::typed::<sift_pg_sys::pg::$ty>($node)
            .and_then(|n| $crate::plan::fields::Child::node_opt(n.$field()))
    };
}
pub(crate) use child;

macro_rules! field {
    (&$node:expr, $ty:ident, $field:ident $(.$member:tt)?) => {
        $crate::pg::planner_node::<sift_pg_sys::pg::$ty>(&$node)
            .map(|n| n.$field()$(.$member)?).unwrap_or_default()
    };
    ($node:expr, $ty:ident, $field:ident $(.$member:tt)?) => {
        $crate::plan::fields::typed::<sift_pg_sys::pg::$ty>($node)
            .map(|n| n.$field()$(.$member)?).unwrap_or_default()
    };
}
pub(crate) use field;

macro_rules! write_fields {
    ($node:expr, $($field:ident = $value:expr),+ $(,)?) => {{
        let node: sift_pg_base::pg::borrow::PgRef<'_, _> = $node;
        $(
            let value = $value;
            // SAFETY: the tag identifies the owner. Each field is written after evaluating the value, without borrowing the node across calls.
            unsafe { (*node.as_ptr()).$field = value };
        )+
    }};
}
pub(crate) use write_fields;

macro_rules! set_fields {
    ($node:expr, $ty:ident, $($field:ident = $value:expr),+ $(,)?) => {{
        let owner = $node;
        $crate::plan::fields::write_fields!(
            $crate::pg::required_node::<sift_pg_sys::pg::$ty>(&owner)?,
            $($field = $value),+
        )
    }};
}
pub(crate) use set_fields;

pub(crate) fn required<T: PgNodeType>(node: NodeOpt<'_>) -> Result<PgRef<'_, T>, sift_host::SiftError> {
    typed(node).ok_or_else(|| sift_host::SiftError::invariant("unexpected planner node type"))
}

impl<'pg> Child<'pg> for Option<&'pg core::ffi::CStr> {
    fn node_opt(self) -> NodeOpt<'pg> {
        unsafe { PgRef::from_raw(self?.as_ptr().cast()) }
    }
}

#[cfg(feature = "testing")]
#[path = "../../tests/plan/fields.rs"]
mod tests;

#[repr(C)]
struct CPlannerParamItem {
    r#type: sift_pg_sys::pg::NodeTag,
    item: *mut sift_pg_sys::pg::Node,
    param_id: i32,
}

#[repr(C)]
struct CAggClauseCosts {
    trans_cost: sift_pg_sys::pg::QualCost,
    final_cost: sift_pg_sys::pg::QualCost,
    transition_space: usize,
}
#[repr(C)]
struct CGroupPathExtraData {
    flags: core::ffi::c_int,
    partial_costs_set: bool,
    agg_partial_costs: CAggClauseCosts,
    agg_final_costs: CAggClauseCosts,
    target_parallel_safe: bool,
    having_qual: *mut sift_pg_sys::pg::Node,
}

#[repr(C)]
struct CIndexClause {
    r#type: sift_pg_sys::pg::NodeTag,
    rinfo: *mut sift_abi::PgNode,
}

#[repr(C)]
struct CCteScanState {
    ss: sift_pg_sys::pg::ScanState,
    eflags: core::ffi::c_int,
    readptr: core::ffi::c_int,
    cteplanstate: *mut sift_pg_sys::pg::PlanState,
}

#[repr(C)]
struct CAppendState {
    ps: sift_pg_sys::pg::PlanState,
    appendplans: *mut *mut sift_pg_sys::pg::PlanState,
    as_nplans: core::ffi::c_int,
    as_whichplan: core::ffi::c_int,
    as_begun: bool,
    as_asyncplans: *mut sift_pg_sys::pg::Bitmapset,
    as_nasyncplans: core::ffi::c_int,
    as_asyncrequests: *mut sift_abi::PgNode,
    as_asyncresults: *mut *mut sift_pg_sys::pg::TupleTableSlot,
    as_nasyncresults: core::ffi::c_int,
    as_syncdone: bool,
    as_nasyncremain: core::ffi::c_int,
    as_needrequest: *mut sift_pg_sys::pg::Bitmapset,
    as_eventset: *mut sift_abi::PgNode,
    as_first_partial_plan: core::ffi::c_int,
    as_pstate: *mut sift_abi::PgNode,
}

#[repr(C)]
struct CAggStatePrefix {
    ss: sift_pg_sys::pg::ScanState,
    aggs: *mut sift_pg_sys::pg::List,
    numaggs: core::ffi::c_int,
    numtrans: core::ffi::c_int,
    aggstrategy: u32,
    aggsplit: u32,
    phase: *mut sift_abi::PgNode,
    numphases: core::ffi::c_int,
    current_phase: core::ffi::c_int,
    peragg: *mut sift_abi::PgNode,
    pertrans: *mut sift_abi::PgNode,
    hashcontext: *mut sift_pg_sys::pg::ExprContext,
    aggcontexts: *mut *mut sift_pg_sys::pg::ExprContext,
    tmpcontext: *mut sift_pg_sys::pg::ExprContext,
}

#[repr(C)]
struct CBitmapPlansState {
    ps: sift_pg_sys::pg::PlanState,
    bitmapplans: *mut *mut sift_pg_sys::pg::PlanState,
    nplans: core::ffi::c_int,
}

const _: () = {
    use core::mem::offset_of;
    assert!(offset_of!(CGroupPathExtraData, having_qual) == 96);
    assert!(offset_of!(CIndexClause, rinfo) == 8);
    assert!(offset_of!(CCteScanState, cteplanstate) == size_of::<sift_pg_sys::pg::ScanState>() + 8);
    assert!(offset_of!(CBitmapPlansState, bitmapplans) == size_of::<sift_pg_sys::pg::PlanState>());
    assert!(offset_of!(CBitmapPlansState, nplans) == size_of::<sift_pg_sys::pg::PlanState>() + 8);
};
