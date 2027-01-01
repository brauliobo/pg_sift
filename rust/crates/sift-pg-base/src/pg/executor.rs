//! What the executor gives to a node: its scan state, slots, expression context and query.
//!
//! PostgreSQL makes these objects, and a reference to one is made once, where PostgreSQL hands it over. It
//! stands for a live object of the backend, so the reads here need no further proof. They read through the
//! pointer and hand out copies, because PostgreSQL changes the object while we hold it.

use core::{cell::Cell, ptr, ptr::NonNull};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel, HostSlot, HostSnap, PgCustomScanState, PgExecutorState, PgExprContext};
use sift_host::SiftError;
use sift_pg_sys::pg::{
    self, CustomScan, CustomScanState, Datum, EState, ExprContext, Oid, ParamListInfoData, PlanState, TupleTableSlot,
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

/// What the descriptor of a slot says about one column.
#[derive(Clone, Copy, Debug)]
pub struct SlotColumn {
    pub type_id: Oid,
    pub size: i16,
    pub by_value: bool,
}

pub trait Slot {
    fn column_count(&self) -> usize;
    /// Column `index`, counted from 0.
    fn column(&self, index: usize) -> Option<SlotColumn>;
    /// The type of column `index`, counted from 0.
    fn column_type(&self, index: usize) -> Option<Oid> {
        self.column(index).map(|column| column.type_id)
    }
    fn is_empty(&self) -> bool;
    /// Whether both slots have columns of the same types.
    fn same_columns(&self, other: &Self) -> bool;
    /// Whether both slots have the same columns and keep their rows in the same way.
    fn same_kind(&self, other: &Self) -> bool;
    /// The address of the row in its table, which is not valid when the row comes from no table.
    fn address(&self) -> CItemPointerData;
    fn table_id(&self) -> Oid;
    /// Says that the row is the one at `address` in the table `table`.
    fn set_address(&self, table: Oid, address: CItemPointerData);
    fn clear(&self) -> Result<(), PgError>;
    fn copy_from(&self, from: &Self) -> Result<(), PgError>;
    /// Makes the slot keep a copy of its row, so that the row outlives what it came from.
    fn materialize(&self) -> Result<(), PgError>;
    /// Takes every column of the row apart at once.
    fn load(&self) -> Result<(), PgError>;
    /// The value of column `index`, counted from 0, or `None` for a null.
    fn value(&self, index: usize) -> Result<Option<Datum>, PgError>;
    /// Clears the slot, lets `fill` set the values of a new row, and stores it. Every column starts as a null.
    /// `fill` runs in a guard.
    ///
    /// # Safety
    /// Each value that `fill` sets must be of the type of its column, with its null mark taken away, and what it
    /// points to must live until the slot is cleared.
    unsafe fn store(&self, fill: impl FnOnce(&[Cell<Datum>], &[Cell<bool>])) -> Result<(), PgError>;
    /// Stores the values of `row`, which stay where they are. The columns that only this slot has become nulls.
    ///
    /// # Safety
    /// This slot must have the columns of `row` first, and `row` must keep its values until this slot is cleared.
    unsafe fn store_columns_of(&self, row: &Self) -> Result<(), PgError>;
    /// Sets the value of column `index` in the row that `store` or `store_columns_of` has stored.
    ///
    /// # Safety
    /// The value must be of the type of the column, and what it points to must live until the slot is cleared.
    unsafe fn set(&self, index: usize, value: Datum);
    /// Stores a row as `store` does, lets `take` read it and clears the slot, all in one guard.
    ///
    /// # Safety
    /// As for `store`, and `take` holds nothing that a jump out of it would leak.
    unsafe fn pass(&self, fill: impl FnOnce(&[Cell<Datum>], &[Cell<bool>]), take: impl FnOnce())
    -> Result<(), PgError>;
    /// Stores a new row with these values, each at its column counted from 0, and a null in every other column.
    ///
    /// # Safety
    /// As for `store`.
    unsafe fn store_values(&self, row: &[(usize, Datum)]) -> Result<(), PgError> {
        if row.iter().any(|&(at, _)| at >= self.column_count()) {
            return Err(SiftError::invariant("a slot has no column at this position").into());
        }
        let fill = |values: &[Cell<Datum>], nulls: &[Cell<bool>]| {
            for &(at, value) in row {
                values[at].set(value);
                nulls[at].set(false);
            }
        };
        // SAFETY: the caller upholds it.
        unsafe { self.store(fill) }
    }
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

    fn column(&self, index: usize) -> Option<SlotColumn> {
        if index >= self.column_count() {
            return None;
        }
        // SAFETY: the descriptor has a column of this number.
        let at = unsafe { &*pg::TupleDescAttr(fields(self).tts_tupleDescriptor, index) };
        Some(SlotColumn { type_id: at.atttypid, size: at.attlen, by_value: at.attbyval })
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
    fn address(&self) -> CItemPointerData {
        let at = fields(self).tts_tid;
        CItemPointerData { bi_hi: at.ip_blkid.bi_hi, bi_lo: at.ip_blkid.bi_lo, ip_posid: at.ip_posid }
    }

    #[inline]
    fn table_id(&self) -> Oid {
        fields(self).tts_tableOid
    }

    #[inline]
    fn set_address(&self, table: Oid, CItemPointerData { bi_hi, bi_lo, ip_posid }: CItemPointerData) {
        // SAFETY: the slot is live, and both fields can hold any value.
        unsafe {
            (*slot(self)).tts_tid = pg::ItemPointerData { ip_blkid: pg::BlockIdData { bi_hi, bi_lo }, ip_posid };
            (*slot(self)).tts_tableOid = table;
        }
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

    fn materialize(&self) -> Result<(), PgError> {
        // SAFETY: the slot is live.
        guard(|| unsafe { pg::ExecMaterializeSlot(slot(self)) })
    }

    fn load(&self) -> Result<(), PgError> {
        if self.is_empty() {
            return Err(SiftError::invariant("a value is read from an empty slot").into());
        }
        // SAFETY: the slot holds a row.
        guard(|| unsafe { pg::slot_getsomeattrs(slot(self), self.column_count() as i32) })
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

    unsafe fn store_columns_of(&self, row: &Self) -> Result<(), PgError> {
        if self.column_count() < row.column_count() {
            return Err(SiftError::invariant("a slot has fewer columns than the row it takes").into());
        }
        // SAFETY: both slots are live, the row has all these columns, and the caller vouches for the values.
        unsafe {
            guard(|| pg::slot_getsomeattrs(slot(row), row.column_count() as i32))?;
            let (from, from_nulls) = cells(row);
            self.store(|values, nulls| {
                values.iter().zip(from).for_each(|(to, from)| to.set(from.get()));
                nulls.iter().zip(from_nulls).for_each(|(to, from)| to.set(from.get()));
            })
        }
    }

    #[inline]
    unsafe fn set(&self, index: usize, value: Datum) {
        let (values, nulls) = cells(self);
        if let (Some(to), Some(null)) = (values.get(index), nulls.get(index)) {
            to.set(value);
            null.set(false);
        }
    }

    #[inline]
    unsafe fn pass(
        &self,
        fill: impl FnOnce(&[Cell<Datum>], &[Cell<bool>]),
        take: impl FnOnce(),
    ) -> Result<(), PgError> {
        // SAFETY: the slot is live, and the caller vouches for the values and for `take`.
        guard(|| unsafe {
            pg::ExecClearTuple(slot(self));
            let (values, nulls) = cells(self);
            nulls.iter().for_each(|null| null.set(true));
            fill(values, nulls);
            pg::ExecStoreVirtualTuple(slot(self));
            take();
            pg::ExecClearTuple(slot(self));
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

/// A plan below a node, which PostgreSQL ends after the node.
#[derive(Debug)]
pub struct Child(NonNull<PlanState>);

impl Child {
    /// The next row, which the child keeps until it is asked for another one. `None` at the end.
    pub fn next(&self) -> Result<Option<&HostSlot>, PgError> {
        // SAFETY: the child is live as long as its node; a null or empty slot tells the end.
        unsafe {
            let row = guard(|| {
                let child = self.0.as_ptr();
                if !(*child).chgParam.is_null() {
                    pg::ExecReScan(child);
                }
                (*child).ExecProcNode.map_or(ptr::null_mut(), |next| next(child))
            })?;
            Ok(handle::<HostSlot, _>(row).filter(|row| !row.is_empty()))
        }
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
    fn start_child(&self, index: usize, flags: i32) -> Result<Child, PgError>;
    /// Starts the outer plan of the node, which EXPLAIN shows like the outer side of a join.
    fn start_outer(&self, flags: i32) -> Result<Child, PgError>;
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

    fn start_child(&self, index: usize, flags: i32) -> Result<Child, PgError> {
        start_plan(self, Some(index), flags)
    }

    fn start_outer(&self, flags: i32) -> Result<Child, PgError> {
        start_plan(self, None, flags)
    }
}

fn start_plan(node: &PgCustomScanState, index: Option<usize>, flags: i32) -> Result<Child, PgError> {
    let estate = node.executor()?;
    let css = scan(node);
    let child = estate.memory().switch(|| {
        guard(|| unsafe {
            let plan = node.plan();
            let child_plan = match index {
                Some(at) => {
                    let plans = super::borrow::PgListRef::<pg::Plan>::from_raw(plan.custom_plans);
                    let Some(child) = plans.get(at) else { return ptr::null_mut() };
                    child.as_ptr()
                }
                None => plan.scan.plan.lefttree,
            };
            let child = pg::ExecInitNode(child_plan, executor(estate), flags);
            if index.is_some() {
                (*css).custom_ps = pg::lappend((*css).custom_ps, child.cast());
            } else {
                (*css).ss.ps.lefttree = child;
            }
            child
        })
    })?;
    let role = if index.is_some() { "child plan at this position" } else { "outer plan" };
    NonNull::new(child).map(Child).ok_or_else(|| missing(role))
}
