use crate::pg::NodeOpt;
use sift_pg_base::pg::borrow::{PgCell, PgCells, PgRef, PgSet};
use sift_pg_base::pg::nodes::PgNodeType;
pub(crate) fn typed<T: PgNodeType>(node: NodeOpt<'_>) -> Option<PgRef<'_, T>> {
    crate::pg::tagged(node)?.cast()
}

pub(crate) fn list_node<C: PgCell>(list: PgCells<'_, C>) -> NodeOpt<'_> {
    unsafe { PgRef::from_raw(list.as_ptr().cast()) }
}

pub(crate) fn set_node(set: PgSet<'_>) -> NodeOpt<'_> {
    unsafe { PgRef::from_raw(set.as_ptr().cast()) }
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

pub(crate) fn group_expressions(rte: NodeOpt<'_>) -> NodeOpt<'_> {
    let entry = typed::<sift_pg_sys::pg::RangeTblEntry>(rte)?;
    unsafe { PgRef::from_raw(sift_pg_sys::version::group_expressions(entry.as_ptr()).cast()) }
}

pub(crate) fn has_group_rte(query: PgRef<'_, sift_pg_sys::pg::Query>) -> bool {
    unsafe { sift_pg_sys::version::has_group_rte(query.as_ptr()) }
}

pub(crate) fn arraycoerce_arg(expr: NodeOpt<'_>) -> NodeOpt<'_> {
    let expr = expr?;
    if crate::plan::cte::leaf::node_tags(Some(expr)).1 != crate::plan::cte::leaf::NK_ACOERCE {
        return None;
    }
    unsafe { PgRef::from_raw(sift_pg_sys::pg_arraycoerce_arg(expr.as_ptr().cast()).cast()) }
}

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

pub(crate) fn window_has_offsets(plan: PgRef<'_, sift_pg_sys::pg::Plan>) -> bool {
    let p = plan.as_ptr().cast();
    if crate::plan::host::client::node_tags(p, false).2 != 11 {
        return false;
    }
    unsafe {
        !sift_pg_sys::pg_window_agg_start(p.cast()).is_null() || !sift_pg_sys::pg_window_agg_end(p.cast()).is_null()
    }
}

pub(crate) fn bitmap_plans(plan: PgRef<'_, sift_pg_sys::pg::Plan>) -> NodeOpt<'_> {
    let p = plan.as_ptr().cast();
    let list = match crate::plan::host::client::node_tags(p, false).2 {
        23 => unsafe { sift_pg_sys::pg_bitmap_and_plans(p.cast()) },
        24 => unsafe { sift_pg_sys::pg_bitmap_or_plans(p.cast()) },
        _ => return None,
    };
    unsafe { PgRef::from_raw(list.cast()) }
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
pub(crate) fn param_id(item: PgRef<'_, sift_pg_sys::pg::Node>) -> i32 {
    unsafe { (*item.as_ptr().cast::<CPlannerParamItem>()).param_id }
}
