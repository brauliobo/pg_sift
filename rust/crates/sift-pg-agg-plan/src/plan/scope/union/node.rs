//! "Sift Scope Union Semi-Probe": keeps the rows whose key is in the union of two scope lists of members.
use super::members::KeyMembers;
use super::{datum_to_i64, union_open_scope_ix};
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::exec;
use crate::plan::scope::pg_leaf::PG_LOCK_ACCESS_SHARE;
use crate::plan::scope::union_probe::{OpenProbe, close_probe, has_member, has_via_key, open_probe};
use core::ffi::CStr;
use core::ptr;
use sift_abi::{HostSlot, HostSnap, PgCustomScanState, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgIntList, PgListRef};
use sift_pg_base::pg::custom_scan::{ChosenPath, CustomNode, NodeScanMethods, PathMethods, PlanPath};
use sift_pg_base::pg::executor::{Child, Executor, ExprScope, ScanNode, Slot};
use sift_pg_base::pg::{PgError, guard};
use sift_pg_sys::pg::{self, CustomScan, Node};
use sift_scope_plan::union_probe::{UnionProbePlan, probes_before_load};

#[unsafe(no_mangle)]
pub static sift_agg_scope_union_semi_probe_methods: NodeScanMethods = NodeScanMethods::new::<UnionSemiProbe>();
pub(super) static PATH: PathMethods = PathMethods::new::<UnionSemiProbe>(UnionSemiProbe::NODE_NAME);

const UNION_PAGE_BYTES: f64 = 8192.0;

#[derive(Debug)]
pub(super) struct UnionSemiProbe {
    rows: Child,
    key: *mut PgNode,
    plan: UnionProbePlan,
    probe: OpenProbe,
    scope_ix: *mut PgNode,
    members: Option<KeyMembers>,
    /// The members to ask for one by one before the whole set is read.
    load_after: u64,
    probed: u64,
    recalled: bool,
    /// Whether the key of the plan makes every row match, once it is known.
    all_match: Option<bool>,
    last: Option<(i64, bool)>,
}

impl PlanPath for UnionSemiProbe {
    fn plan<'a>(path: &ChosenPath<'a>) -> Result<&'a mut CustomScan, PgError> {
        let missing = || SiftError::invariant("the path of a union probe is not complete");
        let (rows, private) = (path.child(0).ok_or_else(missing)?, path.private());
        let (words, key) = (private.get(0).ok_or_else(missing)?, private.get(1).ok_or_else(missing)?);
        let scan = path.scan(&sift_agg_scope_union_semi_probe_methods)?;
        // SAFETY: the planner keeps the path and its plans, and the guard catches an error.
        guard(|| unsafe {
            let copy = |node: *mut Node| pg::copyObjectImpl(node.cast());
            let mut columns = copy(rows.targetlist().as_ptr().cast()).cast::<pg::List>();
            if let Some(member) = private.get(2) {
                let number = pg::list_length(columns) + 1;
                let entry = pg::makeTargetEntry(copy(member.as_ptr()).cast(), number as _, ptr::null_mut(), false);
                columns = pg::lappend(columns, entry.cast());
            }
            scan.scan.plan.lefttree = rows.as_ptr();
            scan.custom_plans = ptr::null_mut();
            scan.custom_scan_tlist = columns;
            scan.custom_exprs = pg::lappend(ptr::null_mut(), copy(key.as_ptr()));
            scan.custom_private = words.as_ptr().cast();
        })?;
        Ok(scan)
    }
}

/// Whether a set of members that was read earlier answers for this snapshot.
pub(crate) fn sets_answer(snapshot: Option<&HostSnap>) -> Result<bool, SiftError> {
    let serializable = (cat::tail::catalog_state()?.3 >> 34) & 1 != 0;
    Ok(!serializable && cat::tail::snapshot_is_mvcc(snapshot.map_or(ptr::null_mut(), HostSnap::as_ptr).cast())? != 0)
}

impl UnionSemiProbe {
    fn has_member(&mut self, node: &PgCustomScanState, member: i64) -> Result<bool, SiftError> {
        let executor = node.executor()?;
        let (snapshot, memory) = (executor.snapshot(), executor.memory());
        if self.members.is_none() && sets_answer(snapshot)? {
            if !self.recalled {
                self.recalled = true;
                self.members = KeyMembers::recall(
                    &self.probe.0,
                    self.scope_ix,
                    snapshot.map_or(ptr::null_mut(), HostSnap::as_ptr).cast(),
                    memory,
                )?;
            }
            if self.members.is_none() {
                if self.probed == self.load_after {
                    self.members = Some(KeyMembers::load(
                        &self.probe.0,
                        self.scope_ix,
                        snapshot.map_or(ptr::null_mut(), HostSnap::as_ptr).cast(),
                        memory,
                    )?);
                }
                self.probed += 1;
            }
        }
        match self.members.as_ref().and_then(|members| members.contains(member)) {
            Some(known) => Ok(known),
            None => has_member(&self.probe.0, member, Some(node.expressions()?), snapshot),
        }
    }

    fn matches(&mut self, node: &PgCustomScanState, member: i64) -> Result<bool, SiftError> {
        let all_match = match (self.all_match, self.plan.via_key) {
            (Some(known), _) => known,
            (None, Some(key)) => has_via_key(&self.probe, key, node.executor()?.snapshot())?,
            (None, None) => false,
        };
        self.all_match = Some(all_match);
        if all_match {
            return Ok(true);
        }
        if let Some((_, known)) = self.last.filter(|&(last, _)| last == member) {
            return Ok(known);
        }
        let found = self.has_member(node, member)?;
        self.last = Some((member, found));
        Ok(found)
    }
}

impl CustomNode for UnionSemiProbe {
    const NODE_NAME: &'static CStr = c"Sift Scope Union Semi-Probe";

    fn begin(node: &PgCustomScanState, flags: i32) -> Result<Self, PgError> {
        let missing = || SiftError::invariant("the plan of a union probe is not complete");
        // SAFETY: the plan keeps both lists: integers, and expressions.
        let (words, keys) = unsafe {
            (PgIntList::from_raw(node.plan().custom_private), PgListRef::<Node>::from_raw(node.plan().custom_exprs))
        };
        let plan = UnionProbePlan::from_words(&words.iter().collect::<Vec<_>>()).ok_or_else(missing)?;
        let key = keys.get(0).ok_or_else(missing)?;
        let rows = node.start_outer(flags)?;
        let key = crate::pg::node_ptr(exec::init_expression(key.as_ptr().cast(), node.as_ptr().cast())?);
        let closed = || SiftError::invariant("a scope of the plan lost an index");
        let probe = open_probe(plan.scope_ix, plan.scope_ord, plan.target_key)?.ok_or_else(closed)?;
        let scope_ix = union_open_scope_ix(plan.scope_ix)?;
        if scope_ix.is_null() {
            return Err(closed().into());
        }
        let blocks = ((plan.member_rows.max(0.0) * 8.0 / UNION_PAGE_BYTES).ceil() as u64).saturating_add(4);
        let load_after = probes_before_load(blocks, plan.probe_rows, plan.member_rows, exec::setup_costs()?.3);
        Ok(Self {
            rows,
            key,
            plan,
            probe,
            scope_ix,
            members: None,
            load_after,
            probed: 0,
            recalled: false,
            all_match: None,
            last: None,
        })
    }

    fn next<'n>(&'n mut self, node: &'n PgCustomScanState) -> Result<Option<&'n HostSlot>, PgError> {
        let (slot, expressions) = (node.slot()?, node.expressions()?);
        while let Some(row) = self.rows.next()? {
            let columns = row.column_count();
            // SAFETY: the plan gives the scan the columns of its child first, and the child keeps the row until it is asked for the next.
            unsafe {
                slot.store_columns_of(row)?;
                expressions.set_scan_row(slot);
            }
            let (value, is_null, kind) = exec::evaluate(self.key, expressions.as_ptr().cast())?;
            let Some(member) = datum_to_i64(value, kind as u32).filter(|_| is_null == 0) else {
                continue;
            };
            if self.matches(node, member)? {
                // SAFETY: a column after those of the child is the member of the union, an integer of the type of the key.
                unsafe { slot.set(columns, value as _) };
                return Ok(Some(slot));
            }
        }
        Ok(None)
    }

    fn rescan(&mut self, _node: &PgCustomScanState) -> Result<(), PgError> {
        (self.all_match, self.last) = (None, None);
        Ok(())
    }

    fn end(mut self, _node: &PgCustomScanState) -> Result<(), PgError> {
        close_probe(&mut self.probe.0)?;
        Ok(cat::index_close(self.scope_ix, PG_LOCK_ACCESS_SHARE)?)
    }
}
