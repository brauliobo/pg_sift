//! "Sift Projection Scan": rows of a table in the order of a projection.

use super::ctx_key::sift_r3_rs_proj_preds_of_keys;
use super::heap::HeapRows;
use super::sort_exec::{SortScan, SortedRow};
use super::sort_open::{
    plan::build_sort_query,
    spec::{SortSpec, StoredColumn},
};
use crate::common::call_eb;
use crate::leaf::ops::pp_f2_store_open_owner;
use crate::preagg::core::abi::CSiftAggProjHost;
use core::{ffi::CStr, mem::size_of, ptr};
use sift_abi::{HostMemCtx, HostRel, HostSlot, PgCustomScanState, PgExplainState};
use sift_host::SiftError;
use sift_pg_agg_plan::ile::keys_src::sift_agg_source_enter;
use sift_pg_base::pg::custom_scan::{ChosenPath, CustomNode, NodeScanMethods, PathMethods, PlanPath, Slots};
use sift_pg_base::pg::executor::{Executor, ExprScope, ScanNode, Slot};
use sift_pg_base::pg::explain::Explain;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, guard};
use sift_pg_f2_scope::preagg::pdl::derived_run::sift_derived_scalar_datum;
use sift_pg_sys::pg::{
    self, AccessShareLock, CustomPath, CustomScan, Oid, RelOptInfo, RelationData, ScanDirection, ScanKeyData,
    SnapshotData, TableScanDesc, TupleTableSlot, TupleTableSlotOps, Tuplesortstate,
};
use sift_pg_table::types::CSiftF2Store;

unsafe extern "C" {
    safe fn sift_f2_slot_ops() -> &'static TupleTableSlotOps;
}

pub(crate) static SCAN: NodeScanMethods = NodeScanMethods::new::<ProjectionScan>();
pub(crate) static PATH: PathMethods = PathMethods::new::<ProjectionScan>(ProjectionScan::NODE_NAME);

/// The projection that the plan node reads, or zero when it is another kind of node.
pub fn projection_of(plan: &CustomScan) -> Result<Oid, SiftError> {
    // SAFETY: `ProjectionScan::plan` made the node from a packed path.
    if SCAN.made(plan) { Ok(unsafe { SortSpec::unpack(plan.custom_private)? }.derived) } else { Ok(0) }
}

/// Whether the relation has a path of this node.
pub fn offered(rel: &RelOptInfo) -> bool {
    // SAFETY: the planner keeps the paths of a live relation.
    unsafe {
        pg::foreach::<CustomPath>(rel.pathlist)
            .any(|path| pg::IsA::<CustomPath>(path.cast()) && (*path).methods == PATH.as_ptr())
    }
}

pub(super) fn table_of(node: &PgCustomScanState) -> Result<*mut RelationData, SiftError> {
    let table = node.table().ok_or_else(|| SiftError::invariant("a projection scan has no table"))?;
    Ok(table.as_ptr().cast())
}

pub(super) fn snapshot_of(node: &PgCustomScanState) -> Result<*mut SnapshotData, PgError> {
    Ok(node.executor()?.snapshot().map_or(ptr::null_mut(), |snapshot| snapshot.as_ptr().cast()))
}

/// Where the rows come from.
#[derive(Debug)]
enum Rows {
    None,
    Projection(SortScan),
    /// The projection cannot answer, and the query asks for no order.
    Table(TableScanDesc),
    /// The projection cannot answer, so the rows of the table are sorted.
    Sorted {
        sort: *mut Tuplesortstate,
        slot: *mut TupleTableSlot,
    },
}

/// One pass over the rows, from the first `next` until a rescan or the end.
#[derive(Debug)]
struct Pass {
    memory: *mut HostMemCtx,
    heap: HeapRows,
    rows: Rows,
    guarded: bool,
    fetched: i64,
}

#[derive(Debug)]
pub(crate) struct ProjectionScan {
    spec: SortSpec,
    /// Null when the table owns the projection.
    index: *mut RelationData,
    derived: *mut RelationData,
    store: *mut CSiftF2Store,
    run: Option<Pass>,
}

impl ProjectionScan {
    fn open_projection(
        &self,
        node: &PgCustomScanState,
        keys: &mut [ScanKeyData],
        limit: i32,
        heap: &mut HeapRows,
        memory: McxtRef<'_>,
    ) -> Result<Option<SortScan>, SiftError> {
        let owner = if self.index.is_null() { table_of(node)? } else { self.index };
        let nkeys = keys.len() as i32;
        let heap_table = if self.index.is_null() { ptr::null_mut() } else { table_of(node)?.cast() };
        let snap = snapshot_of(node)?.cast();
        // SAFETY: the node holds the relations open, and the keys live as long as the run.
        unsafe {
            let preds = sift_r3_rs_proj_preds_of_keys(
                &*self.store,
                (*owner).rd_att.cast(),
                keys.as_ptr().cast(),
                nkeys,
                size_of::<ScanKeyData>(),
                memory,
            )?;
            let Some(preds) = preds else {
                return Ok(None);
            };
            let query = build_sort_query(
                &self.spec,
                limit,
                self.store,
                sift_pg_base::guard::opt_slice(preds, (&self.spec).keys.len()),
            );
            let host = memory.alloc(CSiftAggProjHost {
                derived: self.derived.cast(),
                rel: owner.cast(),
                store: self.store,
                heap: heap_table,
                snap,
                keys: keys.as_mut_ptr().cast(),
                nkeys,
                preds: preds.cast(),
                npreds: nkeys,
                ..Default::default()
            })?;
            SortScan::open(host, &query, self.spec.residual, heap, memory)
        }
    }

    /// The rows of the table, sorted when the query asks for an order.
    fn scan_table(&self, node: &PgCustomScanState, limit: i32, heap: &HeapRows) -> Result<Rows, PgError> {
        let (table, snapshot, slot) = (table_of(node)?, snapshot_of(node)?, heap.slot().as_ptr().cast());
        let order = &self.spec.order;
        let mut columns = order.iter().map(|key| key.heap_att).collect::<Vec<_>>();
        let mut operators = order.iter().map(|key| key.sortop).collect::<Vec<_>>();
        let mut collations = order.iter().map(|key| key.collation).collect::<Vec<_>>();
        let mut nulls_first = order.iter().map(|key| key.nulls_first).collect::<Vec<_>>();
        let (columns, operators) = (columns.as_mut_ptr(), operators.as_mut_ptr());
        let (collations, nulls_first) = (collations.as_mut_ptr(), nulls_first.as_mut_ptr());
        // SAFETY: the node holds the table open, the sort copies the arrays, and the guard catches an error.
        guard(|| unsafe {
            let scan = pg::table_beginscan(table, snapshot, 0, ptr::null_mut());
            if order.is_empty() {
                return Rows::Table(scan);
            }
            let sort = pg::tuplesort_begin_heap(
                (*table).rd_att,
                order.len() as i32,
                columns,
                operators,
                collations,
                nulls_first,
                pg::work_mem,
                ptr::null_mut(),
                pg::TUPLESORT_ALLOWBOUNDED as _,
            );
            if limit > 0 {
                pg::tuplesort_set_bound(sort, limit.into());
            }
            while pg::table_scan_getnextslot(scan, ScanDirection::ForwardScanDirection, slot) {
                pg::CHECK_FOR_INTERRUPTS();
                if heap.passes() {
                    pg::tuplesort_puttupleslot(sort, slot);
                }
            }
            pg::table_endscan(scan);
            pg::tuplesort_performsort(sort);
            let slot = pg::MakeSingleTupleTableSlot((*table).rd_att, &raw const pg::TTSOpsMinimalTuple);
            Rows::Sorted { sort, slot }
        })
    }

    fn start(&self, node: &PgCustomScanState) -> Result<Pass, SiftError> {
        let source = if self.index.is_null() { table_of(node)? } else { self.index };
        let (snapshot, expressions) = (snapshot_of(node)?.cast(), node.expressions()?.as_ptr().cast());
        // SAFETY: the node holds the relation open, and the guard catches an error.
        guard(|| unsafe { sift_agg_source_enter(source.cast(), self.index.is_null(), snapshot) })?;
        let memory = node.executor()?.memory().child(c"sift proj sort scan")?;
        memory.switch(|| {
            // SAFETY: the node keeps the table and its snapshot, and the context lives until `Pass::end`.
            let mut heap = unsafe { HeapRows::begin(node, memory, !self.index.is_null())? };
            // SAFETY: the plan keeps the values, and the node its expression context.
            let (keys, never) = unsafe { self.spec.scan_keys(expressions)? };
            // SAFETY: as above.
            let limit = if never { 0 } else { unsafe { self.spec.row_limit(expressions)? } };
            let (mut rows, mut guarded) = (Rows::None, false);
            if limit != 0 {
                // SAFETY: the node holds the projection open.
                call_eb(|eb| unsafe {
                    (crate::host().sift_rs_r3_horizon_read_guard)(
                        &*self.derived.cast::<sift_abi::HostRel>(),
                        &mut guarded,
                        eb,
                    )
                })?;
                let keys = memory.alloc_slice(&keys)?;
                rows = match self.open_projection(node, keys, limit, &mut heap, memory)? {
                    Some(scan) => Rows::Projection(scan),
                    None => self.scan_table(node, limit, &heap)?,
                };
            }
            Ok(Pass { memory: memory.as_ptr(), heap, rows, guarded, fetched: 0 })
        })
    }

    fn stop(&mut self) -> Result<(), SiftError> {
        let Some(run) = self.run.take() else {
            return Ok(());
        };
        let guarded = run.guarded;
        run.end()?;
        // SAFETY: `start` took the guard for this relation.
        unsafe { (crate::host().sift_horizon_read_unguard)(self.derived.cast(), guarded) };
        Ok(())
    }
}

impl Pass {
    /// Fills the slot with the stored columns, or returns false when one of them does not hold its value.
    fn fill(
        spec: &SortSpec,
        store: &CSiftF2Store,
        row: &SortedRow,
        slot: &HostSlot,
        memory: McxtRef<'_>,
    ) -> Result<bool, PgError> {
        let columns = spec.stored_columns();
        let cell = |column: &StoredColumn| row.cells()[column.leaf as usize];
        if columns.iter().any(|column| cell(column).tag != 0) {
            return Ok(false);
        }
        let to = slot.as_ptr().cast::<TupleTableSlot>();
        // SAFETY: the plan stores columns of the table, whose values are made in the memory of the row.
        unsafe {
            slot.store(|values, nulls| {
                for column in columns.iter().filter(|column| !cell(column).isnull) {
                    let at = column.att as usize - 1;
                    let attribute = pg::TupleDescAttr((*to).tts_tupleDescriptor, at).cast();
                    let leaf = column.leaf.into();
                    let value = sift_derived_scalar_datum(
                        ptr::from_ref(store).cast(),
                        attribute,
                        leaf,
                        cell(column),
                        memory.as_ptr(),
                    );
                    values[at].set(value as _);
                    nulls[at].set(false);
                }
            })?;
        }
        Ok(true)
    }

    fn next(&mut self, spec: &SortSpec, store: &CSiftF2Store, node: &PgCustomScanState) -> Result<bool, SiftError> {
        let slot = node.slot()?;
        slot.clear()?;
        let scan = match &mut self.rows {
            Rows::None => return Ok(false),
            Rows::Projection(scan) => scan,
            rows => return Ok(Self::next_of_table(rows, self.heap.slot(), slot)?),
        };
        let (only_stored, memory) = (spec.stored.is_some(), node.expressions()?.row_memory());
        while let Some(row) = scan.next(&mut self.heap)? {
            let addr = row.tid;
            if only_stored {
                let (current, part) = scan.last_row();
                let current = current && (spec.on_table() || self.heap.is_current(part, addr)?);
                if current && Self::fill(spec, store, &row, slot, memory)? {
                    return Ok(true);
                }
                self.fetched += 1;
            }
            if self.heap.take(addr, slot)? || self.heap.read(addr, slot)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn next_of_table(rows: &Rows, heap_slot: &HostSlot, to: &HostSlot) -> Result<bool, PgError> {
        let (heap_slot, to) = (heap_slot.as_ptr().cast(), to.as_ptr().cast());
        // SAFETY: the run holds the scan or the sort open, and the guard catches an error.
        guard(|| unsafe {
            let (found, from) = match *rows {
                Rows::Table(scan) => {
                    (pg::table_scan_getnextslot(scan, ScanDirection::ForwardScanDirection, heap_slot), heap_slot)
                }
                Rows::Sorted { sort, slot } => {
                    (pg::tuplesort_gettupleslot(sort, true, false, slot, ptr::null_mut()), slot)
                }
                Rows::None | Rows::Projection(_) => return false,
            };
            if found {
                pg::ExecCopySlot(to, from);
            }
            found
        })
    }

    fn end(self) -> Result<(), SiftError> {
        match self.rows {
            Rows::None => {}
            Rows::Projection(scan) => scan.end()?,
            // SAFETY: the run made them, and the guard catches an error.
            Rows::Table(scan) => guard(|| unsafe { pg::table_endscan(scan) })?,
            // SAFETY: as above.
            Rows::Sorted { sort, slot } => guard(|| unsafe {
                pg::ExecDropSingleTupleTableSlot(slot);
                pg::tuplesort_end(sort);
            })?,
        }
        self.heap.end()?;
        // SAFETY: the run was the only user of its memory.
        unsafe { host_mcxt_delete(self.memory) }
    }
}

impl CustomNode for ProjectionScan {
    const NODE_NAME: &'static CStr = c"Sift Projection Scan";

    fn slots(plan: &CustomScan) -> Result<Slots, PgError> {
        // SAFETY: `plan_path` made the node from a packed path.
        let spec = unsafe { SortSpec::unpack(plan.custom_private)? };
        Ok(match spec {
            SortSpec { stored: Some(_), .. } => Slots::Virtual,
            SortSpec { index: 0, .. } => Slots::Table(sift_f2_slot_ops()),
            _ => Slots::BufferHeapTuple,
        })
    }

    fn begin(node: &PgCustomScanState, _flags: i32) -> Result<Self, PgError> {
        // SAFETY: as in `slots`.
        let spec = unsafe { SortSpec::unpack(node.plan().custom_private)? };
        // SAFETY: the planner locked the relations of the plan, and the guard catches an error.
        let (index, derived) = guard(|| unsafe {
            let open = |oid| if oid == 0 { ptr::null_mut() } else { pg::index_open(oid, AccessShareLock) };
            (open(spec.index), open(spec.derived))
        })?;
        let owner = if index.is_null() { table_of(node)? } else { index };
        // SAFETY: the relation is open.
        let store = unsafe { pp_f2_store_open_owner(owner.cast())? }.cast();
        Ok(Self { spec, index, derived, store, run: None })
    }

    fn next<'n>(&'n mut self, node: &'n PgCustomScanState) -> Result<Option<&'n HostSlot>, PgError> {
        if self.run.is_none() {
            self.run = Some(self.start(node)?);
        }
        let Self { spec, store, run: Some(run), .. } = self else {
            return Ok(None);
        };
        // SAFETY: the node keeps the store open, and only reads it.
        let store = unsafe { &**store };
        Ok(if run.next(spec, store, node)? { Some(node.slot()?) } else { None })
    }

    fn rescan(&mut self, _node: &PgCustomScanState) -> Result<(), PgError> {
        Ok(self.stop()?)
    }

    fn end(mut self, _node: &PgCustomScanState) -> Result<(), PgError> {
        self.stop()?;
        // SAFETY: `begin` opened them, and the guard catches an error.
        guard(|| unsafe {
            for relation in [self.derived, self.index] {
                if !relation.is_null() {
                    pg::index_close(relation, AccessShareLock);
                }
            }
        })
    }

    fn explain(
        &mut self,
        _node: &PgCustomScanState,
        _ancestors: Option<&pg::List>,
        out: &PgExplainState,
    ) -> Result<(), PgError> {
        let (rows, fetched) = self.run.as_ref().map_or((None, 0), |run| (Some(&run.rows), run.fetched));
        let stats = match rows {
            Some(Rows::Projection(scan)) => scan.stats(),
            _ => Default::default(),
        };
        let parts = if out.analyze() { stats.nparts } else { -1 };
        // SAFETY: the node holds the projection open, and the guard catches an error.
        guard(|| unsafe { super::am::sift_agg_proj_am_explain(&*self.derived.cast::<HostRel>(), out, parts) })?;
        // SAFETY: the relation cache keeps the name while the relation is open.
        out.text(c"Projection", unsafe { CStr::from_ptr((*(*self.derived).rd_rel).relname.data.as_ptr()) })?;
        if self.spec.stored.is_some() {
            out.boolean(c"Index Only", true)?;
        }
        let Some(rows) = rows.filter(|_| out.analyze()) else {
            return Ok(());
        };
        let source = match rows {
            Rows::Projection(_) => c"Ordered projection",
            Rows::None => c"None",
            Rows::Table(_) | Rows::Sorted { .. } => c"Base relation with bounded sort",
        };
        out.text(c"Source", source)?;
        if self.spec.stored.is_some() && matches!(rows, Rows::Projection(_)) {
            out.integer(c"Heap Fetches", fetched)?;
        }
        let counts = [
            (c"Projection Parts Sought", stats.nseeked.into()),
            (c"Projection Granules Skipped", stats.granules_skipped.into()),
            (c"Projection Granules Read", stats.granules_read.into()),
            (c"Base Parts Read", stats.nbase.into()),
            (c"Base Rows Read", stats.nrest_rows),
        ];
        counts.into_iter().try_for_each(|(label, count)| out.integer(label, count))
    }
}

impl PlanPath for ProjectionScan {
    fn plan<'a>(path: &ChosenPath<'a>) -> Result<&'a mut CustomScan, PgError> {
        // SAFETY: the planner hook packed the private data of the path.
        let spec = unsafe { SortSpec::unpack(path.path().custom_private)? };
        for oid in [spec.index, spec.derived].into_iter().filter(|&oid| oid != 0) {
            path.depends_on(oid)?;
        }
        path.scan(&SCAN)
    }
}
