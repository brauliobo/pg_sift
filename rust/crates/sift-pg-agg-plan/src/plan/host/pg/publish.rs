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
    pub(crate) fn detach(path: PgRef<'a, Path>) -> Result<Self, SiftError> {
        let rel = path.parent().ok_or_else(|| SiftError::invariant("missing path parent"))?;
        if !rel.pathlist().iter().flatten().any(|item| item.as_ptr() == path.as_ptr().cast()) {
            return Err(SiftError::invariant("path is not in its parent relation"));
        }
        let remaining = delete_ptr(rel.pathlist().as_ptr().cast(), path.as_ptr().cast())?;
        crate::plan::host::client::fd_set_ptr(
            rel.as_ptr().cast(),
            crate::plan::host::fields::FD_RELOPTINFO_PATHLIST,
            remaining,
        );
        Ok(Self { path, partial: false })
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
    pub(crate) fn publish_retained(self) -> Result<bool, SiftError> {
        let rel = self.path.parent().ok_or_else(|| SiftError::invariant("missing path parent"))?;
        let partial = self.partial;
        let identity = self.as_ptr().cast();
        self.publish()?;
        let paths = if partial { rel.partial_pathlist() } else { rel.pathlist() };
        Ok(paths.iter().flatten().any(|path| path.as_ptr() == identity))
    }
    pub(crate) fn publish(self) -> Result<(), SiftError> {
        let rel = self.path.parent().ok_or_else(|| SiftError::invariant("missing path parent"))?;
        let add = if self.partial { add_partial_path } else { add_path };
        add(rel.as_ptr().cast(), self.into_raw().cast())
    }
}
