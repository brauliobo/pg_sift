//! The rows of a Top-N in a sort, for a query that no tournament takes.

use crate::abi::pg_leaves::{check_interrupts, invariant_check, plan_eval, sift_plan_row, sift_pwt_finalize};
use crate::abi::win_topn::CSiftAggTopNSpec;
use crate::consts::INT8OID;
use crate::host::{
    sift_agg_input_attno, sift_agg_rel_open, sift_bsort_begin_tuple, sift_bsort_end, sift_bsort_finish,
    sift_bsort_get_slot, sift_bsort_put_slot, sift_bsort_rescan, sift_bsort_set_bound, sift_bsort_skip,
};
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::shared::plan::order_bsort::CSiftBlockSort;
use crate::win::partsort::{CSiftAggBatch, CSiftAggSource};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
use sift_abi::handles::SiftAggVexpr;
use sift_abi::{HostSlot, PgExecutorState, PgExprContext, PgTupleDesc};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, require_cb};
use sift_pg_base::pg::build::{OwnedTupleSlot, SlotKind};
use sift_pg_base::pg::executor::{Executor, ExprScope, Slot};
use sift_pg_base::pg::mcxt::host_mcxt_reset;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::{self, Datum, ExprState, FmgrInfo};

#[derive(Clone, Copy, Debug)]
struct SortColumn {
    attno: i16,
    typid: u32,
    typmod: i32,
    /// `None` for the collation of the type.
    collation: Option<u32>,
}

impl SortColumn {
    const fn of_type(typid: u32) -> Self {
        Self { attno: 0, typid, typmod: -1, collation: None }
    }
}

/// A descriptor in the current memory.
fn describe(columns: &[SortColumn]) -> Result<NonNull<PgTupleDesc>, SiftError> {
    // SAFETY: the descriptor is new and has a place for each column.
    let desc = guard(|| unsafe {
        let desc = pg::CreateTemplateTupleDesc(columns.len() as c_int);
        for (at, column) in (1..).zip(columns) {
            pg::TupleDescInitEntry(desc, at, ptr::null(), column.typid, column.typmod, 0);
            if let Some(collation) = column.collation {
                pg::TupleDescInitEntryCollation(desc, at, collation);
            }
        }
        sift_pwt_finalize(desc.cast());
        desc
    })?;
    NonNull::new(desc.cast()).ok_or_else(|| SiftError::invariant("a Top-N sort has no column descriptor"))
}

/// An empty slot for rows of these columns.
fn slot_of(
    memory: McxtRef<'static>,
    columns: NonNull<PgTupleDesc>,
    kind: SlotKind,
) -> Result<OwnedTupleSlot<'static>, SiftError> {
    // SAFETY: `describe` made the descriptor in `memory`, which outlives the slots.
    Ok(OwnedTupleSlot::new_in(memory, unsafe { &*columns.as_ptr() }, kind)?)
}

/// The rows of the relation, with an address for each.
#[derive(Debug)]
struct Relation(NonNull<CSiftAggSource>);

impl Relation {
    fn callbacks(&self) -> CSiftAggSource {
        // SAFETY: the source is open.
        unsafe { *self.0.as_ptr() }
    }

    /// Puts the addresses of the next group of rows into `rows`, or returns false after the last one.
    fn next(&mut self, rows: &mut Vec<u64>) -> Result<bool, SiftError> {
        let (next, mut batch) = (require_cb(self.callbacks().next, "next")?, CSiftAggBatch::new_zeroed());
        rows.clear();
        // SAFETY: the source is open.
        if !guard(|| unsafe { next(self.0.as_ptr(), &raw mut batch) })? {
            return Ok(false);
        }
        let count = usize::from(batch.n);
        // SAFETY: a batch has an address for each row, and a mask of so many bits or none.
        let (addresses, mask) = unsafe {
            let words = if batch.mask.is_null() { 0 } else { count.div_ceil(64) };
            (opt_slice(batch.tag, count), opt_slice(batch.mask, words))
        };
        let chosen = |at: usize| mask.get(at / 64).is_none_or(|word| word >> (at % 64) & 1 != 0);
        rows.extend(addresses.iter().enumerate().filter(|&(at, _)| chosen(at)).map(|(_, &address)| address));
        Ok(true)
    }

    /// Whether the row still exists. Its columns go into `values` and `nulls`, one for each.
    fn fetch(
        &self,
        address: u64,
        columns: &[i16],
        values: &[Cell<Datum>],
        nulls: &[Cell<bool>],
    ) -> Result<bool, SiftError> {
        let (fetch, count) = (require_cb(self.callbacks().fetch, "fetch")?, columns.len());
        if values.len() != count || nulls.len() != count {
            return Err(SiftError::invariant("a row of a Top-N sort has other columns than its place"));
        }
        let (values, nulls) = (values.as_ptr().cast::<u64>(), nulls.as_ptr().cast::<bool>());
        // SAFETY: the source is open, and the cells have a place for each column.
        Ok(guard(|| unsafe {
            fetch(self.0.as_ptr(), address, columns.as_ptr(), count as i32, values.cast_mut(), nulls.cast_mut())
        })?)
    }

    fn close(self) -> Result<(), SiftError> {
        let close = require_cb(self.callbacks().close, "close")?;
        // SAFETY: the source is open, and this value was the only one that used it.
        Ok(guard(|| unsafe { close(self.0.as_ptr()) })?)
    }
}

#[derive(Clone, Copy, Debug)]
enum Key {
    SortColumn(usize),
    Computed(NonNull<ExprState>),
}

/// Reads the sort keys of a row: columns, and expressions over columns.
#[derive(Debug)]
struct SortKeyReader {
    columns: Vec<i16>,
    slot: OwnedTupleSlot<'static>,
    keys: Vec<Key>,
    scope: NonNull<PgExprContext>,
}

/// Gives the place of a column in the row that the key expressions read, and adds the column when it is new.
unsafe extern "C" fn place_column(columns: *mut c_void, var: *const c_void) -> c_int {
    // SAFETY: `SortKeyReader::new` passes its list, and `sift_plan_row` a column of the expression.
    let (columns, var) = unsafe { (&mut *columns.cast::<Vec<SortColumn>>(), &*var.cast::<pg::Var>()) };
    let known = columns.iter().position(|column| column.attno == var.varattno);
    known.unwrap_or_else(|| {
        let (attno, typid, typmod) = (var.varattno, var.vartype, var.vartypmod);
        columns.push(SortColumn { attno, typid, typmod, collation: Some(var.varcollid) });
        columns.len() - 1
    }) as c_int
}

impl SortKeyReader {
    /// `attnos` has the column of each key, or 0 for an expression.
    fn new(
        memory: McxtRef<'static>,
        spec: &CSiftAggTopNSpec,
        executor: &PgExecutorState,
        attnos: &[i16],
    ) -> Result<Self, SiftError> {
        let mut columns: Vec<SortColumn> = Vec::new();
        let mut keys = Vec::with_capacity(attnos.len());
        for (at, &attno) in attnos.iter().enumerate().filter(|&(_, &attno)| attno != 0) {
            columns.push(SortColumn {
                attno,
                collation: Some(spec.collation[at]),
                ..SortColumn::of_type(spec.key[at].typid)
            });
        }
        let mut read = 0..columns.len();
        for at in 0..attnos.len() {
            let expr = spec.keyexpr[at];
            keys.push(if expr.is_null() {
                Key::SortColumn(read.next().ok_or_else(|| SiftError::invariant("a Top-N key has no column"))?)
            } else {
                let place = place_column as *const ();
                // SAFETY: the plan keeps the expression, and `columns` is not used elsewhere during the call.
                Key::Computed(
                    NonNull::new(guard(|| unsafe {
                        let expr = sift_plan_row(expr.cast(), place.cast_mut().cast(), (&raw mut columns).cast());
                        pg::ExecInitExpr(expr.cast(), ptr::null_mut())
                    })?)
                    .ok_or_else(|| SiftError::invariant("a Top-N sort has no key expression"))?,
                )
            });
        }
        let slot = slot_of(memory, describe(&columns)?, SlotKind::Virtual)?;
        // SAFETY: the query is live, and the expressions read the columns of this slot.
        let scope = guard(|| unsafe { pg::CreateExprContext(executor.as_ptr().cast()) })?;
        let scope = NonNull::new(scope.cast::<PgExprContext>())
            .ok_or_else(|| SiftError::invariant("a Top-N sort has no expression memory"))?;
        // SAFETY: the context is new, and the slot lives in this value until `end` frees the context.
        unsafe { scope.as_ref().set_scan_row(&slot) };
        Ok(Self { columns: columns.into_iter().map(|column| column.attno).collect(), slot, keys, scope })
    }

    /// The keys of the row, which live until the next call, or `None` when the row does not exist any more.
    fn read(&mut self, relation: &Relation, address: u64) -> Result<Option<Vec<Option<Datum>>>, SiftError> {
        let mut found = Ok(false);
        // SAFETY: the source gives values of the types of its columns, which live until its next row. A row that
        // it did not find is not read.
        unsafe { self.slot.store(|values, nulls| found = relation.fetch(address, &self.columns, values, nulls)) }?;
        if !found? {
            return Ok(None);
        }
        // SAFETY: only the keys of the previous row lived in this memory.
        unsafe { host_mcxt_reset(self.scope.as_ref().row_memory().as_ptr())? };
        self.keys.iter().map(|&key| self.key(key)).collect::<Result<_, _>>().map(Some)
    }

    fn key(&self, key: Key) -> Result<Option<Datum>, SiftError> {
        match key {
            Key::SortColumn(at) => Ok(self.slot.value(at)?),
            Key::Computed(expr) => {
                // SAFETY: `expr` is a live `ExprState` compiled for `self.scope`.
                let [value, null, ..] = unsafe { plan_eval(&mut *expr.as_ptr(), self.scope.as_ref()) }?;
                Ok((null == 0).then_some(value as Datum))
            }
        }
    }

    fn end(self) -> Result<(), SiftError> {
        // SAFETY: this value was the only one that used the context.
        Ok(guard(|| unsafe { pg::FreeExprContext(self.scope.as_ptr().cast(), true) })?)
    }
}

/// Whether two rows have equal values of one key.
#[derive(Debug)]
struct SameKey {
    equal: FmgrInfo,
    collation: u32,
}

impl SameKey {
    fn new(sort_operator: u32, collation: u32) -> Result<Self, SiftError> {
        // SAFETY: the calls take any operator, and fill the zeroed function data in the current memory.
        let equal = guard(|| unsafe {
            let mut equal = FmgrInfo {
                fn_addr: None,
                fn_oid: 0,
                fn_nargs: 0,
                fn_strict: false,
                fn_retset: false,
                fn_stats: 0,
                fn_extra: ptr::null_mut(),
                fn_mcxt: ptr::null_mut(),
                fn_expr: ptr::null_mut(),
            };
            pg::fmgr_info(
                pg::get_opcode(pg::get_equality_op_for_ordering_op(sort_operator, ptr::null_mut())),
                &mut equal,
            );
            equal
        })?;
        Ok(Self { equal, collation })
    }

    fn holds(&mut self, a: Option<Datum>, b: Option<Datum>) -> Result<bool, SiftError> {
        let (Some(a), Some(b)) = (a, b) else { return Ok(a.is_none() && b.is_none()) };
        // SAFETY: both values have the type of the key.
        Ok(guard(|| unsafe { pg::FunctionCall2Coll(&raw mut self.equal, self.collation, a, b) })? & 0xff != 0)
    }
}

/// Where a column of the node comes from.
#[derive(Clone, Copy, Debug)]
enum Output {
    Key(usize),
    Fetched(usize),
}

/// The columns that the sort does not carry. They are fetched by address when the node returns the row.
#[derive(Debug)]
struct Fetched {
    columns: Vec<i16>,
    values: Vec<Cell<Datum>>,
    nulls: Vec<Cell<bool>>,
}

/// The finished sort of the rows.
#[derive(Debug)]
pub(super) struct SortedRows {
    relation: Relation,
    sort: NonNull<CSiftBlockSort>,
    keys: SortKeyReader,
    current: OwnedTupleSlot<'static>,
    last: OwnedTupleSlot<'static>,
    same: Vec<SameKey>,
    outputs: Vec<Output>,
    fetched: Fetched,
    /// With `WITH TIES`, the number of rows after which only ties of the last row follow.
    ties_after: Option<i64>,
    given: i64,
}

impl SortedRows {
    /// Reads and sorts the rows. What the sort needs lives in `memory`.
    ///
    /// # Safety
    /// `quals` must be absent or the compiled filter for `input`, which fits the relation of `spec`.
    pub(super) unsafe fn read(
        memory: McxtRef<'static>,
        spec: &CSiftAggTopNSpec,
        executor: &PgExecutorState,
        input: &CSiftAggInput,
        quals: Option<&SiftAggVexpr>,
        columns: &[i16],
        budget: u64,
    ) -> Result<Self, SiftError> {
        memory.switch(|| {
            let source: *const CSiftAggInput = input;
            // SAFETY: the caller vouches for the filter, and the guard catches an error.
            let opened = guard(|| unsafe {
                sift_agg_rel_open(executor.as_ptr(), source.cast(), quals.map_or(ptr::null(), ptr::from_ref), false)
            })?;
            let relation = Relation(
                NonNull::new(opened.cast()).ok_or_else(|| SiftError::invariant("a Top-N sort has no source"))?,
            );
            let attno = |at: usize| match spec.keyexpr[at].is_null() {
                // SAFETY: the input is live.
                true => unsafe { sift_agg_input_attno(source, i32::from(spec.key[at].attno)) as i16 },
                false => 0,
            };
            let count = spec.nkeys as usize;
            let attnos: Vec<i16> = (0..count).map(attno).collect();
            let keys = SortKeyReader::new(memory, spec, executor, &attnos)?;
            let same = spec.sortop.iter().zip(&spec.collation).take(count);
            let same =
                same.map(|(&operator, &collation)| SameKey::new(operator, collation)).collect::<Result<_, _>>()?;
            let mut fetched = Vec::new();
            let outputs = columns.iter().map(|column| {
                attnos.iter().position(|attno| attno == column).map_or_else(
                    || {
                        fetched.push(*column);
                        Output::Fetched(fetched.len() - 1)
                    },
                    Output::Key,
                )
            });
            let outputs = outputs.collect();
            let mut carried: Vec<SortColumn> =
                spec.key[..count].iter().map(|key| SortColumn::of_type(key.typid)).collect();
            if !fetched.is_empty() {
                carried.push(SortColumn::of_type(INT8OID));
            }
            let carried = describe(&carried)?;
            let positions: Vec<i16> = (1..).take(count).collect();
            let nulls_first: Vec<bool> = spec.order[..count].iter().map(|order| order.nulls_first).collect();
            // SAFETY: each array has an entry for each key.
            let sort = guard(|| unsafe {
                sift_bsort_begin_tuple(
                    memory.as_ptr(),
                    carried.as_ptr(),
                    spec.nkeys,
                    positions.as_ptr(),
                    spec.sortop.as_ptr(),
                    spec.collation.as_ptr(),
                    nulls_first.as_ptr(),
                    budget,
                    -1,
                    false,
                )
            })?;
            let mut rows = Self {
                relation,
                sort: NonNull::new(sort).ok_or_else(|| SiftError::invariant("a Top-N sort has no state"))?,
                keys,
                current: slot_of(memory, carried, SlotKind::Minimal)?,
                last: slot_of(memory, carried, SlotKind::Minimal)?,
                same,
                outputs,
                fetched: Fetched {
                    values: fetched.iter().map(|_| Cell::new(0)).collect(),
                    nulls: fetched.iter().map(|_| Cell::new(true)).collect(),
                    columns: fetched,
                },
                ties_after: None,
                given: 0,
            };
            rows.limit(spec, executor)?;
            let input = slot_of(memory, carried, SlotKind::Virtual)?;
            rows.fill(&input)?;
            Ok(rows)
        })
    }

    fn limit(&mut self, spec: &CSiftAggTopNSpec, executor: &PgExecutorState) -> Result<(), SiftError> {
        // SAFETY: the plan keeps both expressions, and the query its parameters.
        let (limit, offset) = unsafe { spec.evaluated_counts(executor.parameters().as_ref())? };
        let Some((limit, bound)) = limit.and_then(|limit| Some((limit, limit.checked_add(offset)?))) else {
            return Ok(());
        };
        if spec.with_ties {
            self.ties_after = Some(if limit == 0 { 0 } else { bound });
        } else if (0..=i64::from(i32::MAX)).contains(&bound) {
            // SAFETY: the sort is live and has no row yet.
            unsafe { sift_bsort_set_bound(self.sort.as_ptr(), bound) };
        }
        Ok(())
    }

    fn fill(&mut self, input: &HostSlot) -> Result<(), SiftError> {
        let mut addresses = Vec::new();
        while self.relation.next(&mut addresses)? {
            check_interrupts()?;
            for &address in &addresses {
                let Some(keys) = self.keys.read(&self.relation, address)? else { continue };
                // SAFETY: the slot has a column for each key, and one for the address when a column is fetched.
                unsafe {
                    input.store(|values, nulls| {
                        let columns = keys.iter().copied().chain([Some(address as Datum)]);
                        for ((value, null), column) in values.iter().zip(nulls).zip(columns) {
                            value.set(column.unwrap_or(0));
                            null.set(column.is_none());
                        }
                    })?;
                }
                // SAFETY: the sort is live and copies the row.
                guard(|| unsafe { sift_bsort_put_slot(self.sort.as_ptr(), input.as_ptr()) })?;
            }
        }
        // SAFETY: the sort is live.
        Ok(guard(|| unsafe { sift_bsort_finish(self.sort.as_ptr()) })?)
    }

    pub(super) fn rescan(&mut self) -> Result<(), SiftError> {
        // SAFETY: the sort is finished.
        Ok(guard(|| unsafe { sift_bsort_rescan(self.sort.as_ptr()) })?)
    }

    /// Goes on after the first `skip` rows of the sort.
    pub(super) fn skip(&mut self, skip: i64) -> Result<(), SiftError> {
        self.given = skip;
        // SAFETY: the sort is finished.
        Ok(guard(|| unsafe { sift_bsort_skip(self.sort.as_ptr(), skip) }).map(drop)?)
    }

    pub(super) fn next(&mut self, slot: &HostSlot) -> Result<bool, SiftError> {
        if self.ties_after == Some(0) || !self.advance()? {
            return Ok(false);
        }
        self.given += 1;
        if self.ties_after == Some(self.given) {
            self.last.copy_from(&self.current)?;
        }
        if !self.fetched.columns.is_empty() {
            self.fetch()?;
        }
        let row = self.outputs.iter().map(|&output| match output {
            Output::Key(at) => Ok(self.current.value(at)?),
            Output::Fetched(at) => Ok((!self.fetched.nulls[at].get()).then(|| self.fetched.values[at].get())),
        });
        let row = row.collect::<Result<Vec<_>, SiftError>>()?;
        // SAFETY: the values have the types of the columns of the node, and live until its next row.
        unsafe {
            slot.store(|values, nulls| {
                for ((value, null), column) in values.iter().zip(nulls).zip(&row) {
                    value.set(column.unwrap_or(0));
                    null.set(column.is_none());
                }
            })?;
        }
        Ok(true)
    }

    /// Reads the next row of the sort into `current`, or returns false after the last row to return.
    fn advance(&mut self) -> Result<bool, SiftError> {
        // SAFETY: the sort is finished, and the slot has its columns.
        if !guard(|| unsafe { sift_bsort_get_slot(self.sort.as_ptr(), true, self.current.as_ptr()) })? {
            return Ok(false);
        }
        if self.ties_after.is_none_or(|rows| self.given < rows) {
            return Ok(true);
        }
        for (at, same) in self.same.iter_mut().enumerate() {
            if !same.holds(self.last.value(at)?, self.current.value(at)?)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn fetch(&self) -> Result<(), SiftError> {
        let Fetched { columns, values, nulls } = &self.fetched;
        let address = self.current.value(self.same.len())?;
        let address = address.ok_or_else(|| SiftError::invariant("a row of a Top-N sort has no address"))?;
        let found = self.relation.fetch(address as u64, columns, values, nulls)?;
        invariant_check(found, "a row of the Top-N sort could not be fetched")
    }

    pub(super) fn end(self) -> Result<(), SiftError> {
        self.keys.end()?;
        drop((self.current, self.last));
        // SAFETY: this value was the only one that used the sort.
        unsafe { sift_bsort_end(self.sort.as_ptr()) };
        self.relation.close()
    }
}
