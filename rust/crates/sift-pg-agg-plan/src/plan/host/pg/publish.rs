use super::*;
pg_action!(add_path, sift_ap_add_path, (rel:Ptr, path:Ptr));
pg_action!(add_partial_path, sift_ap_add_partial_path, (rel:Ptr, path:Ptr));

use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg::Path;

#[must_use]
#[derive(Debug)]
pub struct PathCandidate<'a> {
    path: PgRef<'a, Path>,
    partial: bool,
}
impl<'a> PathCandidate<'a> {
    /// # Safety
    /// The planner just allocated this path for this context. No other owner may publish it.
    pub(crate) unsafe fn new<T>(node: *mut T) -> Result<Self, SiftError> {
        // SAFETY: the caller transfers a fresh Path or Path subclass.
        Ok(Self { path: unsafe { sift_pg_base::pg::planner::live(node)? }, partial: false })
    }
    pub(crate) fn path(&self) -> PgRef<'_, Path> {
        self.path
    }
    pub(crate) fn as_ptr(&self) -> *mut Path {
        self.path.as_ptr()
    }
    pub(crate) fn into_raw(self) -> *mut Path {
        self.path.as_ptr()
    }
    pub(crate) fn parallelism(mut self, partial: bool, safe: bool, workers: i32) -> Self {
        crate::plan::host::rewrite::set::parallelism(self.path(), partial, safe, workers);
        self.partial = partial;
        self
    }
    pub(crate) fn publish(self) -> Result<(), SiftError> {
        let rel = self.path.parent().ok_or_else(|| SiftError::invariant("missing path parent"))?;
        let add = if self.partial { add_partial_path } else { add_path };
        add(rel.as_ptr().cast(), self.into_raw().cast())
    }
}
