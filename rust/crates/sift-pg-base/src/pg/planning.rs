//! One call of the planner, the only place where the lifetime of a planner node begins.
use sift_host::SiftError;
use sift_pg_sys::pg::{self, PlannerInfo};

use super::borrow::PgRef;
use super::nodes::PgNodeType;
use super::{McxtOps, McxtRef, PgError, guard};

/// What the planner works on during one call of a hook, and the memory for the nodes that the hook makes.
///
/// The memory is the context that was current when PostgreSQL called the hook, kept as a value: that of the planner, or the temporary one of the genetic search. PostgreSQL keeps it at least until the hook returns.
/// A node made here is tied to the call like every node read from the root.
#[derive(Clone, Copy, Debug)]
pub struct Planning<'p> {
    root: PgRef<'p, PlannerInfo>,
    memory: McxtRef<'p>,
}

/// Runs `call` for the root that PostgreSQL gave to a planner hook. `call` must work for every lifetime, so no node can leave it:
///
/// ```compile_fail
/// use sift_pg_base::pg::planning::planning;
/// let root = core::ptr::null_mut();
/// let kept = unsafe { planning(root, |plan| Ok::<_, sift_host::SiftError>(plan.root())) };
/// ```
///
/// What does not refer to a node can:
///
/// ```no_run
/// use sift_pg_base::pg::planning::planning;
/// let root = core::ptr::null_mut();
/// let level = unsafe { planning(root, |plan| Ok::<_, sift_host::SiftError>(plan.root().query_level())) };
/// ```
///
/// # Safety
/// Call in a hook of the planner, with the root that PostgreSQL gave to it.
#[inline]
pub unsafe fn planning<R, E: From<SiftError>>(
    root: *mut PlannerInfo,
    call: impl for<'p> FnOnce(Planning<'p>) -> Result<R, E>,
) -> Result<R, E> {
    // SAFETY: the root and the current context stay alive until the hook returns, and `call` ends before that.
    let (root, memory) = unsafe { (PgRef::from_raw(root), McxtRef::from_raw(core::ptr::null_mut())) };
    call(Planning { root: root.ok_or_else(|| SiftError::invariant("the planner gave no root"))?, memory })
}

impl<'p> Planning<'p> {
    #[inline]
    pub const fn root(self) -> PgRef<'p, PlannerInfo> {
        self.root
    }

    /// The memory for what this call makes. [`PgListBuf`](super::build::PgListBuf) and the like take it.
    #[inline]
    pub const fn memory(self) -> McxtRef<'p> {
        self.memory
    }

    /// Another object that PostgreSQL gave to the same hook, such as the relation. `None` for NULL.
    ///
    /// # Safety
    /// NULL, or a complete `T` that lives until the hook returns, with everything that it refers to.
    #[inline]
    pub unsafe fn given<T>(self, raw: *const T) -> Option<PgRef<'p, T>> {
        // SAFETY: the caller upholds it.
        unsafe { PgRef::from_raw(raw) }
    }

    /// A required argument of this hook.
    ///
    /// # Safety
    /// As for `given`, the object and its contents live for this call.
    #[inline]
    pub unsafe fn required<T>(self, raw: *const T) -> Result<PgRef<'p, T>, SiftError> {
        // SAFETY: the hook owns the argument for the lifetime of this planning call.
        unsafe { super::planner::live(raw) }
    }

    /// The node that `make` creates with functions of PostgreSQL, in the memory of this call. An error of PostgreSQL comes back as a value.
    ///
    /// # Safety
    /// `make` gives NULL or a complete new `T` in the current memory context, whose parts live as long as this call.
    pub unsafe fn create<T>(self, make: impl FnOnce() -> *mut T) -> Result<PgRef<'p, T>, PgError> {
        let node = self.memory.switch(|| guard(make))?;
        // SAFETY: the node lies in the memory of this call.
        unsafe { PgRef::from_raw(node) }.ok_or_else(|| SiftError::invariant("PostgreSQL made no node").into())
    }

    /// A deep copy in the memory of this call, also of a node that does not live as long.
    pub fn copy<T: PgNodeType>(self, node: PgRef<'_, T>) -> Result<PgRef<'p, T>, PgError> {
        // SAFETY: the node is live, and its copy is complete and of the same type.
        unsafe { self.create(|| pg::copyObjectImpl(node.as_ptr().cast()).cast()) }
    }
}
