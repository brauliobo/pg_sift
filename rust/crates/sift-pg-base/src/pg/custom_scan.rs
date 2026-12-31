//! Custom scan nodes: a Rust type per node, its paths and its method tables.

use core::{ffi::CStr, marker::PhantomData, mem::offset_of, ptr, ptr::NonNull};
use sift_abi::{HostSlot, PgCustomScanState, PgExplainState};
use sift_host::SiftError;
use sift_pg_sys::pg::{
    self, CustomExecMethods, CustomPath, CustomPathMethods, CustomScan, CustomScanMethods, CustomScanState, EState,
    ExplainState, List, Node, NodeTag, Plan, PlanState, PlannerInfo, RelOptInfo, ScanState, TupleTableSlot,
    TupleTableSlotOps,
};

use super::borrow::{PgListRef, PgRef};
use super::executor::{Executor, ScanNode};
use super::{McxtOps, PgError, PgOwned, entry, guard};

fn live<T>(raw: *mut T, what: &str) -> Result<NonNull<T>, PgError> {
    NonNull::new(raw).ok_or_else(|| SiftError::invariant(format!("a custom scan has no {what}")).into())
}

/// The kind of slot that a node returns its rows in.
#[derive(Clone, Copy, Debug)]
pub enum Slots {
    Virtual,
    MinimalTuple,
    BufferHeapTuple,
    /// The slots of a table access method.
    Table(&'static TupleTableSlotOps),
}

impl Slots {
    fn ops(self) -> *const TupleTableSlotOps {
        match self {
            Self::Virtual => &raw const pg::TTSOpsVirtual,
            Self::MinimalTuple => &raw const pg::TTSOpsMinimalTuple,
            Self::BufferHeapTuple => &raw const pg::TTSOpsBufferHeapTuple,
            Self::Table(ops) => ops,
        }
    }
}

/// The state of a custom scan node, from `BeginCustomScan` to `EndCustomScan`.
///
/// PostgreSQL applies the filter and the projection of the plan to the rows that `next` returns.
///
/// # Release
/// A node that finishes releases its resources in [`end`](Self::end). After an error PostgreSQL calls no
/// method any more. It first releases the files, pins, locks, relations and parallel workers of the query,
/// then drops the state together with the memory of the query. So a `Drop` that can run from the state
/// frees Rust memory only: PostgreSQL has already taken back everything else, and [`guard`](super::guard())
/// refuses calls from there. For the same reason the state owns no memory context, but holds the pointer
/// of a child of the memory of the query and deletes it in `end`.
pub trait CustomNode: Sized + 'static {
    const NODE_NAME: &'static CStr;

    fn slots(_plan: &CustomScan) -> Result<Slots, PgError> {
        Ok(Slots::Virtual)
    }

    /// Runs in the memory context of the query. With `EXEC_FLAG_EXPLAIN_ONLY` in `flags` no row is read.
    fn begin(node: &PgCustomScanState, flags: i32) -> Result<Self, PgError>;

    /// The next row, in a slot of the kind that [`slots`](Self::slots) tells, or `None` at the end. The row is
    /// read until the next call.
    fn next<'n>(&'n mut self, node: &'n PgCustomScanState) -> Result<Option<&'n HostSlot>, PgError>;

    /// Starts over. The children and the expressions of the plan are reset afterwards.
    fn rescan(&mut self, node: &PgCustomScanState) -> Result<(), PgError>;

    /// Ends the scan. The children end afterwards.
    fn end(self, _node: &PgCustomScanState) -> Result<(), PgError> {
        Ok(())
    }

    /// `ancestors` are the plans above the node, which name the parameters that they pass down.
    fn explain(
        &mut self,
        _node: &PgCustomScanState,
        _ancestors: Option<&List>,
        _out: &PgExplainState,
    ) -> Result<(), PgError> {
        Ok(())
    }
}

#[repr(C)]
struct NodeState {
    css: CustomScanState,
    owned: *mut core::ffi::c_void,
}

const _: () = assert!(offset_of!(NodeState, css) == 0);

/// The state of the node, or `None` before `begin` has made it. Every callback asks for it once.
#[inline]
fn owned<N: CustomNode>(node: &PgCustomScanState) -> Result<Option<PgOwned<'_, N>>, PgError> {
    // SAFETY: every node of these methods starts with a `NodeState`, and only `begin` sets the pointer.
    unsafe {
        let state = (*node.as_ptr().cast::<NodeState>()).owned;
        Ok(if state.is_null() { None } else { Some(PgOwned::from_opaque(state)?) })
    }
}

#[inline]
fn running<'s, N: CustomNode>(owned: &'s mut Option<PgOwned<'_, N>>) -> Result<&'s mut N, PgError> {
    owned.as_mut().and_then(PgOwned::get).ok_or_else(|| SiftError::invariant("the custom scan does not run").into())
}

/// `CustomExecMethods` of a node type.
struct Exec<N>(PhantomData<N>);

impl<N: CustomNode> Exec<N> {
    const METHODS: &'static CustomExecMethods = &CustomExecMethods {
        CustomName: N::NODE_NAME.as_ptr(),
        BeginCustomScan: Some(begin::<N>),
        ExecCustomScan: Some(exec::<N>),
        EndCustomScan: Some(end::<N>),
        ReScanCustomScan: Some(rescan::<N>),
        MarkPosCustomScan: None,
        RestrPosCustomScan: None,
        EstimateDSMCustomScan: None,
        InitializeDSMCustomScan: None,
        ReInitializeDSMCustomScan: None,
        InitializeWorkerCustomScan: None,
        ShutdownCustomScan: None,
        ExplainCustomScan: Some(explain::<N>),
    };
}

/// `CustomScanMethods` as a `static`: PostgreSQL finds it by name, and planner code compares its address.
#[repr(transparent)]
#[derive(Debug)]
pub struct NodeScanMethods(CustomScanMethods);

// SAFETY: the table holds a name and functions, and nothing changes it.
unsafe impl Sync for NodeScanMethods {}

impl NodeScanMethods {
    pub const fn new<N: CustomNode>() -> Self {
        Self::named::<N>(N::NODE_NAME)
    }

    /// A second plan name for the same node type.
    pub const fn named<N: CustomNode>(name: &'static CStr) -> Self {
        Self(CustomScanMethods { CustomName: name.as_ptr(), CreateCustomScanState: Some(create::<N>) })
    }

    #[inline]
    pub const fn as_ptr(&'static self) -> *const CustomScanMethods {
        &raw const self.0
    }

    /// Whether these methods belong to the plan node.
    pub fn made(&'static self, plan: &CustomScan) -> bool {
        ptr::eq(plan.methods, &raw const self.0)
    }

    /// Lets PostgreSQL find the node when it reads a plan. Call once, when the library is loaded.
    pub fn register(&'static self) -> Result<(), PgError> {
        // SAFETY: the table is static, and the guard catches an error.
        guard(|| unsafe { pg::RegisterCustomScanMethods(&raw const self.0) })
    }
}

/// Turns the path that the planner chose into the plan of the node.
pub trait PlanPath {
    fn plan<'a>(path: &ChosenPath<'a>) -> Result<&'a mut CustomScan, PgError>;
}

/// `CustomPathMethods` as a `static`.
#[repr(transparent)]
#[derive(Debug)]
pub struct PathMethods(CustomPathMethods);

// SAFETY: as for `NodeScanMethods`.
unsafe impl Sync for PathMethods {}

impl PathMethods {
    pub const fn new<P: PlanPath>(name: &'static CStr) -> Self {
        Self(CustomPathMethods {
            CustomName: name.as_ptr(),
            PlanCustomPath: Some(plan_path::<P>),
            ReparameterizeCustomPathByChild: None,
        })
    }

    #[inline]
    pub const fn as_ptr(&'static self) -> *const CustomPathMethods {
        &raw const self.0
    }
}

/// What the planner passes with the path that it chose.
#[derive(Debug)]
pub struct ChosenPath<'a> {
    root: NonNull<PlannerInfo>,
    rel: NonNull<RelOptInfo>,
    path: NonNull<CustomPath>,
    targets: *mut List,
    clauses: *mut List,
    plans: *mut List,
    borrow: PhantomData<&'a mut PlannerInfo>,
}

impl<'a> ChosenPath<'a> {
    #[inline]
    pub const fn root(&self) -> *mut PlannerInfo {
        self.root.as_ptr()
    }

    #[inline]
    pub fn path(&self) -> &CustomPath {
        // SAFETY: the planner keeps the path until the plan is complete.
        unsafe { self.path.as_ref() }
    }

    /// A plan node with the targets, the filter, the child plans and the private data of the path.
    pub fn scan(&self, methods: &'static NodeScanMethods) -> Result<&'a mut CustomScan, PgError> {
        // SAFETY: the planner passed live nodes, and the guard catches an error of an allocation.
        guard(|| unsafe {
            let (path, scan) = (self.path.as_ref(), sift_pg_sys::makeNode!(CustomScan));
            (*scan).scan.plan.targetlist = self.targets;
            (*scan).scan.plan.qual = pg::extract_actual_clauses(self.clauses, false);
            (*scan).scan.scanrelid = self.rel.as_ref().relid;
            (*scan).flags = path.flags;
            (*scan).custom_plans = self.plans;
            (*scan).custom_private = path.custom_private;
            (*scan).methods = &raw const methods.0;
            &mut *scan
        })
    }

    /// The private data of the path.
    #[inline]
    pub fn private(&self) -> PgListRef<'a, Node> {
        // SAFETY: the planner keeps the path and what it refers to until the plan is complete.
        unsafe { PgListRef::from_raw(self.path().custom_private) }
    }

    /// The plan of a path below this one.
    #[inline]
    pub fn child(&self, index: usize) -> Option<PgRef<'a, Plan>> {
        // SAFETY: the planner made these plans, and each begins with a `Plan`.
        unsafe {
            let plan = PgListRef::<Node>::from_raw(self.plans).get(index)?;
            PgRef::from_raw(plan.as_ptr().cast())
        }
    }

    /// Makes a change of the relation `oid` invalidate the plan.
    pub fn depends_on(&self, oid: pg::Oid) -> Result<(), PgError> {
        // SAFETY: as in `scan`.
        guard(|| unsafe {
            let glob = self.root.as_ref().glob;
            (*glob).relationOids = pg::lappend_oid((*glob).relationOids, oid);
        })
    }
}

unsafe extern "C-unwind" fn plan_path<P: PlanPath>(
    root: *mut PlannerInfo,
    rel: *mut RelOptInfo,
    path: *mut CustomPath,
    targets: *mut List,
    clauses: *mut List,
    plans: *mut List,
) -> *mut Plan {
    // SAFETY: the planner calls this, and the frame holds only plain values.
    unsafe {
        entry::run(ptr::null_mut(), || {
            let chosen = ChosenPath {
                root: live(root, "planner")?,
                rel: live(rel, "relation")?,
                path: live(path, "path")?,
                targets,
                clauses,
                plans,
                borrow: PhantomData,
            };
            P::plan(&chosen).map(|scan| ptr::from_mut(scan).cast())
        })
    }
}

unsafe extern "C-unwind" fn create<N: CustomNode>(plan: *mut CustomScan) -> *mut Node {
    // SAFETY: the executor calls this with a plan of the node, and the frame holds only plain values.
    unsafe {
        entry::run(ptr::null_mut(), || {
            let plan = live(plan, "plan")?.as_ref();
            let slots = N::slots(plan)?.ops();
            guard(|| {
                let css = pg::newNode::<NodeState>(NodeTag::T_CustomScanState).cast::<CustomScanState>();
                (*css).flags = plan.flags;
                (*css).methods = Exec::<N>::METHODS;
                (*css).slotOps = slots;
                css.cast()
            })
        })
    }
}

/// Runs a callback of the executor with its node.
///
/// # Safety
/// As [`entry::run`], and `css` is the node that PostgreSQL passed.
#[inline]
unsafe fn on_node<T, F>(css: *mut CustomScanState, body: F) -> T
where
    F: FnOnce(&PgCustomScanState) -> Result<T, PgError>,
{
    // SAFETY: the caller upholds both contracts.
    unsafe { entry::run(ptr::null_mut(), || body(live(css.cast::<PgCustomScanState>(), "node")?.as_ref())) }
}

unsafe extern "C-unwind" fn begin<N: CustomNode>(css: *mut CustomScanState, _estate: *mut EState, flags: i32) {
    // SAFETY: the executor calls this once per node, and the frame holds only plain values.
    unsafe {
        on_node(css, |node| {
            let state = N::begin(node, flags)?;
            (*node.as_ptr().cast::<NodeState>()).owned = node.executor()?.memory().own(state)?.as_opaque();
            Ok(())
        });
    }
}

unsafe extern "C-unwind" fn exec<N: CustomNode>(css: *mut CustomScanState) -> *mut TupleTableSlot {
    // SAFETY: the node is live, and an error passes a frame without values that need `Drop`.
    unsafe { pg::ExecScan(&raw mut (*css).ss, Some(next::<N>), Some(recheck::<N>)) }
}

unsafe extern "C-unwind" fn next<N: CustomNode>(ss: *mut ScanState) -> *mut TupleTableSlot {
    // SAFETY: `exec` passed the scan state at the start of its node.
    unsafe {
        on_node(ss.cast(), |node| {
            let mut state = owned::<N>(node)?;
            let Some(row) = running(&mut state)?.next(node)? else {
                return Ok(ptr::null_mut());
            };
            let row = row.as_ptr().cast::<TupleTableSlot>();
            if (*row).tts_ops != (*ss.cast::<CustomScanState>()).slotOps {
                return Err(SiftError::invariant("a custom scan returned a slot of another kind").into());
            }
            Ok(row)
        })
    }
}

/// Runs when an update checks a row again that another transaction has changed, with the new row in `slot`.
/// A join has no table of its own: it gives its next row, from children that read the new rows.
unsafe extern "C-unwind" fn recheck<N: CustomNode>(ss: *mut ScanState, slot: *mut TupleTableSlot) -> bool {
    // SAFETY: as in `next`; both slots have the columns of the scan.
    unsafe {
        if (*(*ss).ps.plan.cast::<pg::Scan>()).scanrelid != 0 {
            return true;
        }
        let row = next::<N>(ss);
        if !row.is_null() && row != slot {
            pg::ExecCopySlot(slot, row);
        }
        !row.is_null()
    }
}

/// The plans below the node, that of `start_outer` last.
///
/// # Safety
/// The node is live.
unsafe fn children(css: *mut CustomScanState) -> impl Iterator<Item = *mut PlanState> {
    // SAFETY: the caller upholds it.
    unsafe {
        let outer = (*css).ss.ps.lefttree;
        pg::foreach::<PlanState>((*css).custom_ps).chain((!outer.is_null()).then_some(outer))
    }
}

unsafe extern "C-unwind" fn rescan<N: CustomNode>(css: *mut CustomScanState) {
    // SAFETY: as in `begin`; the children are live until the node ends.
    unsafe {
        on_node(css, |node| {
            running(&mut owned::<N>(node)?)?.rescan(node)?;
            guard(|| {
                let changed = (*css).ss.ps.chgParam;
                for child in children(css) {
                    if !changed.is_null() {
                        pg::UpdateChangedParamSet(child, changed);
                    }
                    if (*child).chgParam.is_null() {
                        pg::ExecReScan(child);
                    }
                }
                pg::ExecScanReScan(&raw mut (*css).ss);
            })
        });
    }
}

unsafe extern "C-unwind" fn end<N: CustomNode>(css: *mut CustomScanState) {
    // SAFETY: as in `rescan`.
    unsafe {
        on_node(css, |node| {
            if let Some(state) = owned::<N>(node)?.and_then(PgOwned::take) {
                state.end(node)?;
            }
            guard(|| children(css).for_each(|child| pg::ExecEndNode(child)))
        });
    }
}

unsafe extern "C-unwind" fn explain<N: CustomNode>(
    css: *mut CustomScanState,
    ancestors: *mut List,
    es: *mut ExplainState,
) {
    // SAFETY: as in `begin`, and PostgreSQL passed a live EXPLAIN state and list.
    unsafe {
        on_node(css, |node| {
            let out = live(es.cast::<PgExplainState>(), "EXPLAIN state")?.as_ref();
            if let Some(state) = owned::<N>(node)?.as_mut().and_then(PgOwned::get) {
                state.explain(node, ancestors.as_ref(), out)?;
            }
            Ok(())
        });
    }
}
