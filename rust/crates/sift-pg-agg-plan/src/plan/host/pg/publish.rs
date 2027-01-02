use super::*;
use crate::pg::required_node;
use crate::plan::fields::set_fields;
#[inline]
fn add_path(rel: Ptr, path: Ptr) -> Result<(), SiftError> {
    crate::plan_path_pg::cte::paths::add_path(rel, path)
}
#[inline]
fn add_partial_path(rel: Ptr, path: Ptr) -> Result<(), SiftError> {
    crate::plan_path_pg::cte::paths::add_partial_path(rel, path)
}

use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::{Node, Path, PlannerInfo, RangeTblEntry, RelOptInfo};

pub(crate) struct RelationPaths<'p> {
    rel: PgRef<'p, RelOptInfo>,
}

impl<'p> RelationPaths<'p> {
    pub(crate) fn inspect<R>(rel: PgRef<'p, RelOptInfo>, read: impl FnOnce(&Self) -> R) -> R {
        read(&Self::new(rel))
    }
    pub(in crate::plan) fn new(rel: PgRef<'p, RelOptInfo>) -> Self {
        Self { rel }
    }
    pub(crate) fn relation(&self) -> PgRef<'p, RelOptInfo> {
        self.rel
    }
    pub(crate) fn cheapest_matching(
        &self,
        keep: impl Fn(PgRef<'_, Node>) -> Result<bool, SiftError>,
    ) -> Result<Option<PgRef<'_, Path>>, SiftError> {
        let mut selected = Vec::new();
        for node in self.paths().iter().flatten() {
            if keep(node)? {
                selected.push(node);
            }
        }
        if selected.is_empty() {
            return Ok(None);
        }
        let subset = sift_pg_base::pg::exprs::list_of(&selected)?;
        let copy = make_or_copy(26, self.rel.as_ptr().cast())?;
        let rel = required_node::<RelOptInfo>(&copy)?;
        set_fields!(copy, RelOptInfo, pathlist = subset.as_ptr().cast());
        cheapest(copy)?;
        let chosen = rel.cheapest_total_path();
        Ok(selected.into_iter().find_map(|item| item.cast::<Path>().filter(|&path| Some(path) == chosen)))
    }
    pub(crate) fn paths(&self) -> PgListRef<'_, Node> {
        self.rel.pathlist()
    }
    pub(crate) fn partial(&self) -> PgListRef<'_, Node> {
        self.rel.partial_pathlist()
    }
    pub(crate) fn detach(&mut self, index: usize) -> Result<PathCandidate<'p>, SiftError> {
        let list = self.rel.pathlist();
        let path = list
            .get(index)
            .and_then(|node| node.cast::<Path>())
            .ok_or_else(|| SiftError::invariant("missing path in relation"))?;
        let remaining = delete_ptr(list.as_ptr().cast(), path.as_ptr().cast())?;
        set_fields!(self.rel.as_ptr().cast(), RelOptInfo, pathlist = remaining.cast());
        Ok(PathCandidate { path, owner: self.rel, partial: false })
    }
}

#[must_use]
#[derive(Debug)]
pub struct PathCandidate<'a> {
    path: PgRef<'a, Path>,
    owner: PgRef<'a, RelOptInfo>,
    partial: bool,
}
impl<'a> PathCandidate<'a> {
    /// # Safety
    /// The planner just allocated this path for this context. No other owner may publish it.
    pub(crate) unsafe fn new<T>(node: *mut T) -> Result<Self, SiftError> {
        // SAFETY: the caller transfers a fresh Path or Path subclass.
        let path = crate::plan::host::invoke::planner_live!(node)?;
        let rel = PgRef::<Path>::parent(path).ok_or_else(|| SiftError::invariant("missing path parent"))?;
        Ok(Self { path, owner: rel, partial: false })
    }
    pub(crate) fn path<'candidate>(&'candidate self) -> PgRef<'candidate, Path> {
        self.path
    }
    pub(crate) fn owner(&self) -> PgRef<'a, RelOptInfo> {
        self.owner
    }
    pub(crate) fn into_raw(self) -> *mut Path {
        self.path.as_ptr()
    }
    pub(crate) fn parallelism(mut self, partial: bool, safe: bool, workers: i32) -> Self {
        crate::plan::host::rewrite::set::parallelism(self.path(), partial, safe, workers);
        self.partial = partial;
        self
    }
    pub(crate) fn publish_or_wrap(
        self,
        lists: &mut RelationPaths<'_>,
        wrap: impl for<'child> FnOnce(&'child Self) -> Result<Option<PathCandidate<'child>>, SiftError>,
    ) -> Result<bool, SiftError> {
        let Some(parent) = wrap(&self)? else {
            self.publish(lists)?;
            return Ok(false);
        };
        let partial = parent.partial;
        let identity = parent.path.as_ptr().cast();
        parent.publish(lists)?;
        let paths = if partial { lists.partial() } else { lists.paths() };
        if !paths.iter().flatten().any(|path| path.as_ptr() == identity) {
            self.publish(lists)?;
        }
        Ok(true)
    }
    pub(crate) fn publish(self, lists: &mut RelationPaths<'_>) -> Result<(), SiftError> {
        if lists.rel != self.owner {
            return Err(SiftError::invariant("candidate belongs to another relation"));
        }
        let add = if self.partial { add_partial_path } else { add_path };
        add(lists.rel.as_ptr().cast(), self.into_raw().cast())
    }
}

pub extern "C" fn sift_agg_sip_rel_paths(
    root: Option<PgRef<'_, PlannerInfo>>,
    rel: Option<PgRef<'_, RelOptInfo>>,
    _rti: u32,
    rte: Option<PgRef<'_, RangeTblEntry>>,
) {
    crate::ile_pg_entry!((), {
        crate::plan::host::invoke::raw!(sift_pg_base::pg::planning::planning(root.as_ptr(), |query| {
            let mut lists = RelationPaths::new(query.required(rel.as_ptr())?);
            crate::ile::sip_plan::sip_rel_paths_impl(query.root(), &mut lists, query.required(rte.as_ptr())?)
        }))
    })
}
