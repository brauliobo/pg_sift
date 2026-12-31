//! What the executor gives to a node: its scan state, slots, expression context and query.
//!
//! PostgreSQL makes these objects, and a reference to one is made once, where PostgreSQL hands it over. It
//! stands for a live object of the backend, so the reads here need no further proof. They read through the
//! pointer and hand out copies, because PostgreSQL changes the object while we hold it.

use core::{cell::Cell, ffi::CStr, ptr, ptr::NonNull};
use sift_abi::{
    HostMemCtx, HostRel, HostSlot, HostSnap, PgCustomScanState, PgExecutorState, PgExplainState, PgExprContext,
};
use sift_host::SiftError;
use sift_pg_sys::pg::{
    self, CustomScan, CustomScanState, Datum, EState, ExplainState, ExprContext, Oid, ParamListInfoData, PlanState,
    TupleTableSlot,
};

use super::{McxtOps, McxtRef, PgError, guard};
use crate::guard::opt_slice;

/// The object at `raw`, or `None` for a null pointer.
///
/// # Safety
/// `raw` must be null or point to a live object of the kind that `T` names, for `'a`.
#[inline]
unsafe fn handle<'a, T, R>(raw: *mut R) -> Option<&'a T> {
    // SAFETY: the caller upholds it, and a handle has no bytes to read.
    unsafe { raw.cast::<T>().as_ref() }
}

fn missing(what: &str) -> PgError {
    SiftError::invariant(format!("the executor gave no {what}")).into()
}

pub trait Slot {
    fn column_count(&self) -> usize;
    /// The type of column `index`, counted from 0.
    fn column_type(&self, index: usize) -> Option<Oid>;
    fn is_empty(&self) -> bool;
    /// Whether both slots have columns of the same types.
    fn same_columns(&self, other: &Self) -> bool;
    /// Whether both slots have the same columns and keep their rows in the same way.
    fn same_kind(&self, other: &Self) -> bool;
    fn clear(&self) -> Result<(), PgError>;
    fn copy_from(&self, from: &Self) -> Result<(), PgError>;
    /// The value of column `index`, counted from 0, or `None` for a null.
    fn value(&self, index: usize) -> Result<Option<Datum>, PgError>;
    /// Clears the slot, lets `fill` set the values of a new row, and stores it. Every column starts as a null.
    /// `fill` runs in a guard.
    ///
    /// # Safety
    /// Each value that `fill` sets must be of the type of its column, with its null mark taken away, and what it
    /// points to must live until the slot is cleared.
    unsafe fn store(&self, fill: impl FnOnce(&[Cell<Datum>], &[Cell<bool>])) -> Result<(), PgError>;
}

#[inline]
fn slot(slot: &HostSlot) -> *mut TupleTableSlot {
    slot.as_ptr().cast()
}

/// The fields of a slot, as they are now.
#[inline]
fn fields(at: &HostSlot) -> TupleTableSlot {
    // SAFETY: the slot is live.
    unsafe { *slot(at) }
}

/// The values and the null marks of a slot.
#[inline]
fn cells(at: &HostSlot) -> (&[Cell<Datum>], &[Cell<bool>]) {
    let count = at.column_count();
    if count == 0 {
        return (&[], &[]);
    }
    // SAFETY: a slot with a descriptor has initialized arrays with an entry for each column. PostgreSQL
    // writes them too, which the cells allow.
    unsafe {
        let TupleTableSlot { tts_values: values, tts_isnull: nulls, .. } = fields(at);
        (opt_slice(values.cast(), count), opt_slice(nulls.cast(), count))
    }
}

impl Slot for HostSlot {
    #[inline]
    fn column_count(&self) -> usize {
        // SAFETY: the descriptor of a live slot is null or complete.
        unsafe { fields(self).tts_tupleDescriptor.as_ref() }.map_or(0, |columns| columns.natts as usize)
    }

    fn column_type(&self, index: usize) -> Option<Oid> {
        if index >= self.column_count() {
            return None;
        }
        // SAFETY: the descriptor has a column of this number.
        Some(unsafe { (*pg::TupleDescAttr(fields(self).tts_tupleDescriptor, index)).atttypid })
    }

    #[inline]
    fn is_empty(&self) -> bool {
        u32::from(fields(self).tts_flags) & pg::TTS_FLAG_EMPTY as u32 != 0
    }

    #[inline]
    fn same_columns(&self, other: &Self) -> bool {
        if ptr::eq(fields(self).tts_tupleDescriptor, fields(other).tts_tupleDescriptor) {
            return true;
        }
        let count = self.column_count();
        other.column_count() == count && (0..count).all(|at| other.column_type(at) == self.column_type(at))
    }

    #[inline]
    fn same_kind(&self, other: &Self) -> bool {
        ptr::eq(fields(self).tts_ops, fields(other).tts_ops) && self.same_columns(other)
    }

    #[inline]
    fn clear(&self) -> Result<(), PgError> {
        // SAFETY: the slot is live.
        guard(|| unsafe { pg::ExecClearTuple(slot(self)) }).map(drop)
    }

    fn copy_from(&self, from: &Self) -> Result<(), PgError> {
        if from.is_empty() || !self.same_columns(from) {
            return Err(SiftError::invariant("a slot is copied from an empty slot or to one with other columns").into());
        }
        // SAFETY: both slots are live and have the same columns.
        guard(|| unsafe { pg::ExecCopySlot(slot(self), slot(from)) }).map(drop)
    }

    #[inline]
    fn value(&self, index: usize) -> Result<Option<Datum>, PgError> {
        let (values, nulls) = cells(self);
        let (Some(value), Some(null)) = (values.get(index), nulls.get(index)) else {
            return Err(SiftError::invariant("a slot has no column at this position").into());
        };
        if index >= fields(self).tts_nvalid as usize {
            if self.is_empty() {
                return Err(SiftError::invariant("a value is read from an empty slot").into());
            }
            // SAFETY: the slot holds a row and has the column.
            guard(|| unsafe { pg::slot_getsomeattrs(slot(self), index as i32 + 1) })?;
        }
        Ok((!null.get()).then(|| value.get()))
    }

    #[inline]
    unsafe fn store(&self, fill: impl FnOnce(&[Cell<Datum>], &[Cell<bool>])) -> Result<(), PgError> {
        // SAFETY: the slot is live, and the caller vouches for the values.
        guard(|| unsafe {
            pg::ExecClearTuple(slot(self));
            let (values, nulls) = cells(self);
            nulls.iter().for_each(|null| null.set(true));
            fill(values, nulls);
            pg::ExecStoreVirtualTuple(slot(self));
        })
    }
}

pub trait Executor {
    /// The memory of the query.
    fn memory(&self) -> McxtRef<'_>;
    fn snapshot(&self) -> Option<&HostSnap>;
    /// The values of the external parameters, or null when the query has none.
    fn parameters(&self) -> *mut ParamListInfoData;
    /// Whether the statement measures its nodes, as `EXPLAIN ANALYZE` does.
    fn instrumented(&self) -> bool;
}

#[inline]
fn executor(estate: &PgExecutorState) -> *mut EState {
    estate.as_ptr().cast()
}

impl Executor for PgExecutorState {
    #[inline]
    fn memory(&self) -> McxtRef<'_> {
        // SAFETY: the executor state lives in this context.
        unsafe { McxtRef::from_raw((*executor(self)).es_query_cxt.cast::<HostMemCtx>()) }
    }

    #[inline]
    fn snapshot(&self) -> Option<&HostSnap> {
        // SAFETY: the query keeps its snapshot registered.
        unsafe { handle((*executor(self)).es_snapshot) }
    }

    #[inline]
    fn parameters(&self) -> *mut ParamListInfoData {
        // SAFETY: the executor state is live, and the pointer is only copied.
        unsafe { (*executor(self)).es_param_list_info }
    }

    #[inline]
    fn instrumented(&self) -> bool {
        // SAFETY: as above.
        unsafe { (*executor(self)).es_instrument != 0 }
    }
}

pub trait ExprScope {
    /// The memory of one row, which PostgreSQL resets before it asks for the next one.
    fn row_memory(&self) -> McxtRef<'_>;
    /// Makes the expressions read the columns of the scan from `row`.
    ///
    /// # Safety
    /// The slot must have the columns that the expressions were compiled for, and live until another one is set.
    unsafe fn set_scan_row(&self, row: &HostSlot);
}

#[inline]
fn expressions(context: &PgExprContext) -> *mut ExprContext {
    context.as_ptr().cast()
}

impl ExprScope for PgExprContext {
    #[inline]
    fn row_memory(&self) -> McxtRef<'_> {
        // SAFETY: an expression context has this memory as long as it lives.
        unsafe { McxtRef::from_raw((*expressions(self)).ecxt_per_tuple_memory.cast::<HostMemCtx>()) }
    }

    #[inline]
    unsafe fn set_scan_row(&self, row: &HostSlot) {
        // SAFETY: the context is live, and the caller vouches for the slot.
        unsafe { (*expressions(self)).ecxt_scantuple = slot(row) };
    }
}

/// The node of a custom scan.
pub trait ScanNode {
    fn plan(&self) -> &CustomScan;
    fn executor(&self) -> Result<&PgExecutorState, PgError>;
    /// The slot for the rows of the scan.
    fn slot(&self) -> Result<&HostSlot, PgError>;
    fn expressions(&self) -> Result<&PgExprContext, PgError>;
    /// Whether a parameter that the plan reads has a new value since the last scan.
    fn parameters_changed(&self) -> bool;
    /// The table that the plan scans, or `None` when it scans no single table.
    fn table(&self) -> Option<&HostRel>;
    /// Starts the plan at `index` in `custom_plans`, also after `begin`. EXPLAIN shows it, and it is rescanned
    /// and ended with this node.
    fn start_child(&self, index: usize, flags: i32) -> Result<NonNull<PlanState>, PgError>;
}

#[inline]
fn scan(node: &PgCustomScanState) -> *mut CustomScanState {
    node.as_ptr().cast()
}

struct Parts<'a> {
    plan: &'a CustomScan,
    executor: Option<&'a PgExecutorState>,
    slot: Option<&'a HostSlot>,
    expressions: Option<&'a PgExprContext>,
    table: Option<&'a HostRel>,
}

#[inline]
fn parts(node: &PgCustomScanState) -> Parts<'_> {
    // SAFETY: the node is live and its plan is a `CustomScan`. The plan, the query, its open relations and the
    // slots of the node live at least as long as the node.
    unsafe {
        let at = &raw const (*scan(node)).ss;
        Parts {
            plan: &*(*at).ps.plan.cast(),
            executor: handle((*at).ps.state),
            slot: handle((*at).ss_ScanTupleSlot),
            expressions: handle((*at).ps.ps_ExprContext),
            table: handle((*at).ss_currentRelation),
        }
    }
}

impl ScanNode for PgCustomScanState {
    #[inline]
    fn plan(&self) -> &CustomScan {
        parts(self).plan
    }

    #[inline]
    fn executor(&self) -> Result<&PgExecutorState, PgError> {
        parts(self).executor.ok_or_else(|| missing("query state"))
    }

    #[inline]
    fn slot(&self) -> Result<&HostSlot, PgError> {
        parts(self).slot.ok_or_else(|| missing("scan slot"))
    }

    #[inline]
    fn expressions(&self) -> Result<&PgExprContext, PgError> {
        parts(self).expressions.ok_or_else(|| missing("expression context"))
    }

    #[inline]
    fn parameters_changed(&self) -> bool {
        // SAFETY: the node is live.
        unsafe { !(*scan(self)).ss.ps.chgParam.is_null() }
    }

    #[inline]
    fn table(&self) -> Option<&HostRel> {
        parts(self).table
    }

    fn start_child(&self, index: usize, flags: i32) -> Result<NonNull<PlanState>, PgError> {
        let (css, estate) = (scan(self), executor(self.executor()?));
        let child = self.executor()?.memory().switch(|| {
            // SAFETY: the index is checked against the plans, and the guard catches an error of the child.
            guard(|| unsafe {
                let plans = (*(*css).ss.ps.plan.cast::<CustomScan>()).custom_plans;
                if index >= pg::list_length(plans) as usize {
                    return ptr::null_mut();
                }
                let child = pg::ExecInitNode(pg::lfirst(pg::list_nth_cell(plans, index)), estate, flags);
                (*css).custom_ps = pg::lappend((*css).custom_ps, child.cast());
                child
            })
        })?;
        NonNull::new(child).ok_or_else(|| missing("child plan at this position"))
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Property<'a> {
    Text(&'a CStr),
    Integer(i64),
    Boolean(bool),
}

/// The output of `EXPLAIN` for one node.
pub trait Explain {
    fn analyze(&self) -> bool;
    fn verbose(&self) -> bool;
    fn property(&self, label: &CStr, value: Property<'_>) -> Result<(), PgError>;

    fn text(&self, label: &CStr, value: &CStr) -> Result<(), PgError> {
        self.property(label, Property::Text(value))
    }

    fn integer(&self, label: &CStr, value: i64) -> Result<(), PgError> {
        self.property(label, Property::Integer(value))
    }

    fn boolean(&self, label: &CStr, value: bool) -> Result<(), PgError> {
        self.property(label, Property::Boolean(value))
    }
}

/// Whether the statement asks for `ANALYZE` and for `VERBOSE`.
#[inline]
fn options(out: &PgExplainState) -> (bool, bool) {
    let out = out.as_ptr().cast::<ExplainState>();
    // SAFETY: PostgreSQL passed a live state.
    unsafe { ((*out).analyze, (*out).verbose) }
}

impl Explain for PgExplainState {
    #[inline]
    fn analyze(&self) -> bool {
        options(self).0
    }

    #[inline]
    fn verbose(&self) -> bool {
        options(self).1
    }

    fn property(&self, label: &CStr, value: Property<'_>) -> Result<(), PgError> {
        let (out, label) = (self.as_ptr().cast(), label.as_ptr());
        // SAFETY: the state is live, and the texts live for the call.
        guard(|| unsafe {
            match value {
                Property::Text(text) => pg::ExplainPropertyText(label, text.as_ptr(), out),
                Property::Integer(number) => pg::ExplainPropertyInteger(label, ptr::null(), number, out),
                Property::Boolean(flag) => pg::ExplainPropertyBool(label, flag, out),
            }
        })
    }
}
