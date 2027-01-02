pub use crate::plan::host::join::{p2u, u2p};
pub mod aggregate_nodes;
pub mod ast;
pub mod exec;
pub mod exports;
pub mod host;
pub mod hybrid;

pub mod qual;
use crate::plan::host::operations;
use sift_host::SiftError;
#[inline]
pub fn op_d(
    sub: u64,
    mut a: crate::plan::host::operations::ApStarPlan,
) -> Result<crate::plan::host::operations::ApStarPlan, SiftError> {
    a.action = sub;
    operations::star_plan(&mut a)?;
    Ok(a)
}
#[inline]
pub(crate) fn op_e<T: operations::ApAction>(
    op: fn(&mut T) -> Result<(), SiftError>,
    sub: u64,
    mut a: T,
) -> Result<T, SiftError> {
    a.set_action(sub);
    op(&mut a)?;
    Ok(a)
}
#[cfg(feature = "host-pg")]
pub(super) fn star_plan_op(
    sub: u64,
    ptrs: [crate::pg::NodeOpt<'_>; 5],
    u: [u64; 2],
    kind: i64,
) -> Result<operations::ApStarPlan, SiftError> {
    star_plan_op_i(sub, ptrs, u, [kind, 0])
}
#[cfg(feature = "host-pg")]
pub(super) fn star_plan_op_i(
    sub: u64,
    ptrs: [crate::pg::NodeOpt<'_>; 5],
    u: [u64; 2],
    i: [i64; 2],
) -> Result<operations::ApStarPlan, SiftError> {
    use sift_pg_base::pg::borrow::PgRefOpt;
    let ap = operations::ApStarPlan {
        plan: ptrs[0].as_ptr().cast(),
        input: ptrs[1].as_ptr().cast(),
        expression: ptrs[2].as_ptr().cast(),
        target: ptrs[3].as_ptr().cast(),
        relation: ptrs[4].as_ptr().cast(),
        value: u[0],
        flags: u[1],
        kind: i[0],
        attribute: i[1],
        ..Default::default()
    };
    op_d(sub, ap)
}

#[derive(Debug)]
pub struct ScanRelation(core::ptr::NonNull<sift_abi::HostRel>);
impl ScanRelation {
    pub fn node(&self) -> crate::pg::NodeOpt<'_> {
        unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(self.0.as_ptr().cast()) }
    }
    fn open(oid: u64, kind: RelationKind) -> Result<Self, SiftError> {
        use crate::plan::host::pg;
        let lock = sift_pg_base::pg::LockMode::ACCESS_SHARE;
        let ptr = match kind {
            RelationKind::Index => pg::index_open(oid, lock)?,
            RelationKind::Table => pg::table_open(oid, lock)?,
            RelationKind::Any => pg::relation_open(oid, lock, 0)?,
        };
        core::ptr::NonNull::new(ptr.cast()).map(Self).ok_or_else(|| SiftError::invariant("null scan relation"))
    }
}
enum RelationKind {
    Index,
    Table,
    Any,
}
#[cfg(feature = "host-pg")]
macro_rules! live_node {
    ($ptr:expr) => {
        unsafe { sift_pg_base::pg::planner::live($ptr)? }
    };
}
#[cfg(feature = "host-pg")]
pub(super) use live_node;
#[cfg(feature = "host-pg")]
macro_rules! switch_live {
    ($memory:expr, $body:expr) => {{
        use sift_pg_base::pg::McxtOps;
        $memory.switch(|| {
            let res: Result<*mut sift_abi::PgNode, sift_host::SiftError> = $body;
            let node = res?;
            unsafe { sift_pg_base::pg::planner::live(node) }
        })
    }};
}
#[cfg(feature = "host-pg")]
pub(super) use switch_live;
#[cfg(feature = "host-pg")]
macro_rules! opt_nodes {
    ($($ptr:expr),+ $(,)?) => {
        [$($ptr),+].map(|ptr| unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(ptr) })
    };
}
#[cfg(feature = "host-pg")]
pub(super) use opt_nodes;
#[cfg(feature = "host-pg")]
pub(crate) fn init_node<'pg, T: sift_pg_base::pg::nodes::PgNodeType>(
    tag: u64,
    init: impl FnOnce(&mut T),
) -> Result<sift_pg_base::pg::borrow::PgRef<'pg, sift_abi::PgNode>, SiftError> {
    let node = crate::plan::host::pg::make_or_copy(tag, core::ptr::null_mut())?;
    unsafe {
        let typed = crate::plan::fields::required::<T>(sift_pg_base::pg::borrow::PgRef::from_raw(node))?;
        init(&mut *typed.as_ptr());
        sift_pg_base::pg::planner::live(node)
    }
}
