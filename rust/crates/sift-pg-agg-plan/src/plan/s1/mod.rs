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
