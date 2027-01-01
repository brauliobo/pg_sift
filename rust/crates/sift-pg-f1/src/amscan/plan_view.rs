//! What the planner holds of a relation, an index and the attributes an expression reads.
use crate::abi::pg_req::F1A_FIRST_LOW_INVALID_ATTNO as FIRST_LOW_INVALID_ATTNO;
use crate::leaf::pg;
use core::ptr::{self, NonNull};
use sift_abi::{HostRel, PgBitmapset};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_sys::pg::Node;
/// A relation of the query being planned.
#[derive(Copy, Clone)]
pub(crate) struct PlanRel<'a> {
    pub targets: PgListRef<'a, Node>,
    pub restrictions: PgListRef<'a, Node>,
    pub indexes: PgListRef<'a, Node>,
    pub paths: PgListRef<'a, Node>,
    pub relids: PgSet<'a>,
    pub lateral: PgSet<'a>,
    pub relid: u32,
    pub kind: i32,
    pub pages: f64,
    pub tuples: f64,
    pub rows: f64,
}
/// # Safety
/// `rel` is a `RelOptInfo` of the planner that lives for `'a`.
pub(super) unsafe fn plan_rel<'a>(rel: NonNull<Node>) -> PlanRel<'a> {
    // SAFETY: forwarded from the caller.
    unsafe {
        let r = pg::scan_relation_info(rel.as_ptr().cast(), false, ptr::null_mut());
        let list = |l: *mut sift_abi::PgList| PgListRef::from_raw(l.cast());
        PlanRel {
            targets: list(r.0),
            restrictions: list(r.1),
            indexes: list(r.2),
            paths: list(r.3),
            relids: PgSet::from_raw(r.4.cast()),
            lateral: PgSet::from_raw(r.5.cast()),
            relid: r.6,
            kind: r.7,
            pages: r.8,
            tuples: r.9,
            rows: r.10,
        }
    }
}
/// The relation the planner hooks are called for.
///
/// # Safety
/// `rel` stands for a `RelOptInfo` that lives as long as the borrow.
pub(super) unsafe fn hook_rel(rel: &HostRel) -> PlanRel<'_> {
    // SAFETY: forwarded from the caller.
    unsafe { plan_rel(NonNull::new_unchecked(rel.as_ptr().cast())) }
}
/// One index of a relation being planned.
#[derive(Copy, Clone)]
pub(crate) struct PlanIndex<'a> {
    pub node: PgRef<'a, Node>,
    /// The `RelOptInfo` of its table.
    pub rel: NonNull<sift_abi::HostRelOptInfo>,
    pub targets: PgListRef<'a, Node>,
    pub opfamilies: &'a [u32],
    pub keys: &'a [i32],
    pub collations: &'a [u32],
    pub canreturn: &'a [bool],
    pub types: &'a [u32],
    pub oid: u32,
    pub am: u32,
    pub nkeys: usize,
    pub pages: f64,
    pub partial: bool,
    pub hypothetical: bool,
}
/// # Safety
/// `node` is an `IndexOptInfo` of the planner that lives for `'a`.
pub(super) unsafe fn plan_index<'a>(node: PgRef<'a, Node>) -> Result<PlanIndex<'a>, SiftError> {
    // SAFETY: the arrays of an index have one entry for each key or column.
    unsafe {
        let r = pg::index_info(node.as_ptr().cast(), false, false);
        let (nkeys, ncolumns) = (r.9.max(0) as usize, r.10.max(0) as usize);
        let rel = NonNull::new(r.0).ok_or_else(|| SiftError::invariant("an index without its table"))?;
        Ok(PlanIndex {
            node,
            rel,
            targets: PgListRef::from_raw(r.1.cast()),
            opfamilies: opt_slice(r.2, nkeys),
            keys: opt_slice(r.3, ncolumns),
            collations: opt_slice(r.4, nkeys),
            canreturn: opt_slice(r.5, ncolumns),
            types: opt_slice(r.6, nkeys),
            oid: r.7,
            am: r.8,
            nkeys,
            pages: r.11,
            partial: r.12,
            hypothetical: r.13,
        })
    }
}
/// A set of attribute numbers, as PostgreSQL offsets them.
#[derive(Copy, Clone, Default)]
pub(crate) struct Attnos(Option<NonNull<PgBitmapset>>);
impl Attnos {
    /// Adds the attributes of `relid` that an expression or a list of them reads.
    pub(super) fn pull<T>(&mut self, node: Option<PgRef<'_, T>>, relid: u32) -> Result<(), SiftError> {
        let node = node.map_or(ptr::null_mut(), |n| n.as_ptr().cast());
        // SAFETY: the node is live, and the set is grown in the planner's context.
        let grown = unsafe { pg::pull_varattnos(self.set().as_ptr().cast(), node, relid) }?;
        self.0 = NonNull::new(grown.cast());
        Ok(())
    }
    /// The attributes of `relid` that a relation gives out and filters by.
    pub(super) fn read_by(rel: &PlanRel<'_>, relid: u32) -> Result<Self, SiftError> {
        let mut used = Self::default();
        // SAFETY: a list is a node.
        used.pull(unsafe { PgRef::<Node>::from_raw(rel.targets.as_ptr().cast()) }, relid)?;
        for ri in rel.restrictions.iter().flatten() {
            // SAFETY: the restrictions of a relation are `RestrictInfo` nodes.
            let (clause, ..) = unsafe { pg::pseudoconstant(&*ri.as_ptr().cast()) };
            used.pull(clause, relid)?;
        }
        Ok(used)
    }
    /// A copy without the attribute `attno`.
    pub(super) fn without(self, attno: i32) -> Result<Self, SiftError> {
        let number = attno - FIRST_LOW_INVALID_ATTNO;
        // SAFETY: the set is live.
        let rest = unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                let copy = sift_pg_agg_exec::shared::externs::bms_copy(self.set().as_ptr().cast());
                sift_pg_agg_exec::shared::externs::bms_del_member(copy, number)
            })?
        };
        Ok(Self(NonNull::new(rest.cast())))
    }
    pub(super) fn contains(self, attno: i32) -> bool {
        self.set().contains((attno - FIRST_LOW_INVALID_ATTNO) as u32)
    }
    pub(super) fn is_empty(self) -> bool {
        self.set().is_empty()
    }
    pub(super) fn iter(&self) -> impl Iterator<Item = i32> + '_ {
        self.set().iter().map(|n| n as i32 + FIRST_LOW_INVALID_ATTNO)
    }
    fn set(&self) -> PgSet<'_> {
        // SAFETY: the set lives as long as planning.
        unsafe { PgSet::from_raw(self.0.map_or(ptr::null_mut(), NonNull::as_ptr).cast()) }
    }
}
