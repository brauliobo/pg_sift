use crate::host::p_list_nth;
use crate::scope::store::cfg::maps;
use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_predicate_col;
use crate::scope::store::cfg::structs::{CChunkRef, CGranuleView, CScopeCfgFull};
use crate::scope::store::map_cells::CSiftScopeMapMeasure;
use crate::scope::store::pg::phase_stats::{sift_pg_col_value_lanes, sift_pg_store_is_table, sift_pg_w5a_col_map_info};
use crate::scope::store::pg::{pg_alloc_copy, pg_try_copy, reads, storage};
use crate::scope::store::slot_meta_rt::sift_f2s_slot_phys;
use crate::scope::store::structs::{CScopeParts, CScopeSlot};
use crate::shared::CColView;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSlot, PgExprContext};
use sift_f2_scope_store::cfg_plan::{
    SIFT_CHUNK_ALL_NULL, apply_null_filter_rows, eval_null_filter_chunk_fast, eval_null_match,
};
use sift_host::SiftError;
use sift_pg_base::cstr::{cstr_bytes, cstr_lossy};
use sift_pg_base::guard::{call_host, opt_slice};
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::mcxt::pg_own_box;
use sift_pg_base::pg::{PgError, PgMcxtGuard, SqlState};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::CChunk;
use sift_pg_f2_storage::storage::abi::granule::exc_entries;
use sift_pg_f2_storage::storage::abi::structs::CSiftRowBuf;
use sift_pg_f2_storage::storage::granule::dec::exports::{sift_chunk_close, sift_r3_chunk_open};
use sift_pg_sys::pg::ExprState;
use sift_pg_table::types::CColDef;
/// The place of a table column among the `natts` columns of an index.
pub(crate) fn index_column(index: &HostRel, natts: i32, att: i16) -> Option<usize> {
    let mut columns = ptr::null_mut();
    // SAFETY: the index is open, and its key vector has one entry for each column.
    let columns = unsafe {
        reads::sift_f2s_pg_rel_indkey_find(index.as_ptr(), &raw mut columns);
        opt_slice(columns, natts.max(0) as usize)
    };
    columns.iter().position(|&column| column == att)
}
pub(crate) unsafe fn sift_pg_list_has_str(list: *const c_void, s: *const c_char) -> bool {
    let target = unsafe { sift_pg_base::cstr::cstr_bytes(s) };
    unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_char>(list.cast()) }
        .any(|nm| !nm.is_null() && unsafe { CStr::from_ptr(nm) }.to_bytes() == target)
}
/// The columns that a clause reads, one entry for each place.
///
/// # Safety
/// The clause is a list of expressions, or null.
pub(crate) unsafe fn clause_columns(clause: *const c_void) -> Result<Vec<i16>, SiftError> {
    let mut vars = ptr::null_mut();
    // SAFETY: the caller answers for the clause, and the list holds variables.
    unsafe {
        call_host(|err| storage::sift_f2s_pg_pull_var_clause(clause.cast(), &raw mut vars, err))?;
        Ok(list_iter_ptr::<c_void>(vars.cast()).map(|var| sift_pg_sys::pg_var_attno(var.cast())).collect())
    }
}
/// Whether each slot of the list is the map measure that the plan names: its value column and its key.
///
/// # Safety
/// The list is one of the planner: the slot, the value column from 1 on, and the key.
pub(crate) unsafe fn map_slots_match(cfg: &CScopeCfgFull, first: i32, slots: *const c_void) -> bool {
    // SAFETY: the caller answers for the list; the measures of `cfg` live as long as it does.
    unsafe {
        let measures = cfg.map_meas.as_ref().map_or(&[][..], |maps| &maps.entry[..usize::from(maps.n)]);
        list_iter_ptr::<c_void>(slots.cast()).all(|entry| {
            let int = |at| reads::sift_f2s_pg_int_val(p_list_nth(entry.cast(), at).cast()) as i32;
            let (slot, mut key) = (int(0), ptr::null_mut());
            let place = usize::try_from(slot - first).ok().filter(|_| slot < i32::from(cfg.shape.nmeas));
            let Some(measure) = place.and_then(|place| measures.get(place)) else {
                return false;
            };
            reads::sift_f2s_pg_str_val(p_list_nth(entry.cast(), 2).cast(), &raw mut key);
            measure.key[0] != 0
                && i32::from(measure.val_leaf) + 1 == int(1)
                && CStr::from_ptr(measure.key.as_ptr().cast()).to_bytes() == cstr_bytes(key)
        })
    }
}
/// The WHERE clause of a scope, made ready for the rows of its parts.
#[derive(Debug)]
pub(crate) struct ScopePredicate {
    columns: Vec<ClauseColumn>,
    test: Test,
}
#[derive(Copy, Clone, Debug)]
struct ClauseColumn {
    att: i32,
    leaf: i32,
    lanes: i32,
}
#[derive(Debug)]
enum Test {
    /// `column IS NULL`, or `IS NOT NULL`, on a leaf.
    Null {
        leaf: i32,
        want: bool,
    },
    Clause(ClauseTest),
}
/// A clause in the executor of PostgreSQL. Its state goes with the memory context of the parts.
#[derive(Debug)]
struct ClauseTest {
    clause: *mut ExprState,
    context: *mut PgExprContext,
    slot: *mut HostSlot,
}
/// Where the cells of a row are.
#[derive(Copy, Clone)]
enum Cells<'a> {
    Buffered(*const CSiftRowBuf),
    Granule { views: &'a [CColView], slot: &'a CScopeSlot, granule: &'a CGranuleView },
}
/// An open column chunk of a granule.
struct OpenChunk(CChunk);
impl CScopeParts {
    pub(crate) fn predicate(&self) -> Option<&ScopePredicate> {
        // SAFETY: the field is null or a predicate that lives in the memory context of the parts.
        unsafe { self.predicate.as_ref() }
    }
    fn leaf_def(&self, leaf: i32) -> &CColDef {
        // SAFETY: the store and its schema live as long as the parts, and a leaf is a column of it.
        unsafe { &*(*self.f2_store().schema).cols.add(leaf as usize) }
    }
    fn refused(&self, what: &str, leaf: i32) -> SiftError {
        // SAFETY: a column has a name.
        let name = unsafe { cstr_lossy(self.leaf_def(leaf).name) };
        PgError::new(SqlState::new(b"22023"), format!("invalid scope WHERE {what}: \"{name}\"")).into()
    }
    /// The column of a part that holds a leaf. A part that stores it under another type is refused.
    ///
    /// # Safety
    /// The slot is one of these parts.
    unsafe fn stored_column(&self, slot: &CScopeSlot, leaf: i32) -> Result<i32, SiftError> {
        // SAFETY: the caller answers for the slot.
        unsafe {
            let column = pg_try_copy(|| sift_f2s_slot_phys(self, slot, leaf))?;
            let mut mode = 0;
            if !slot.map.get().is_null() {
                sift_pg_w5a_col_map_info(slot.map.get(), leaf, ptr::null_mut(), &mut mode, ptr::null_mut());
            }
            if column < 0 || mode != 0 { Err(self.refused("column", leaf)) } else { Ok(column) }
        }
    }
}
impl ScopePredicate {
    /// The predicate of the scope, or null without one, in the memory context of the parts.
    ///
    /// # Safety
    /// The parts have their relation, table, store and configuration.
    pub(crate) unsafe fn of(p: &CScopeParts) -> Result<*const Self, SiftError> {
        // SAFETY: the caller answers for the parts.
        unsafe {
            let clause = p.cfg().predicate;
            if clause.is_null() {
                return Ok(ptr::null());
            }
            let mut columns = Vec::<ClauseColumn>::new();
            for att in clause_columns(clause)? {
                if columns.iter().any(|column| column.att == i32::from(att)) {
                    continue;
                }
                let mut leaf = -1;
                sift_f2b_hook_cfg_predicate_col(
                    p.rel.cast::<sift_abi::HostRel>().as_ref(),
                    &*p.store_ptr().cast(),
                    att,
                    &mut leaf,
                )?;
                columns.push(ClauseColumn { att: att.into(), leaf, lanes: sift_pg_col_value_lanes(p.leaf_def(leaf)) });
            }
            let test = match null_test(p, clause, &columns)? {
                Some(test) => test,
                None => Test::Clause(ClauseTest::of(p, clause)?),
            };
            Ok(pg_own_box(p.cx, Self { columns, test })?.0)
        }
    }
    /// Marks the stored columns that the test of a granule reads.
    ///
    /// # Safety
    /// The slot is one of the parts.
    pub(crate) unsafe fn mark_read(
        &self,
        p: &CScopeParts,
        slot: &CScopeSlot,
        want: &mut [bool],
    ) -> Result<(), SiftError> {
        for leaf in self.columns.iter().flat_map(|column| column.leaf..column.leaf + column.lanes) {
            // SAFETY: the caller answers for the slot.
            want[unsafe { p.stored_column(slot, leaf) }? as usize] = true;
        }
        Ok(())
    }
    /// Whether a row that is still in memory passes.
    ///
    /// # Safety
    /// The buffer is one of the store of the parts and has the row.
    pub(crate) unsafe fn keeps_buffered(
        &self,
        p: &CScopeParts,
        rows: *const CSiftRowBuf,
        row: usize,
    ) -> Result<bool, SiftError> {
        // SAFETY: the caller answers for the buffer.
        unsafe {
            match &self.test {
                &Test::Null { leaf, want } => {
                    let view = pg_try_copy(|| crate::host::sift_f2_rowbuf_view(&*rows, leaf))?;
                    let tag = if view.tag.is_null() { 0 } else { *view.tag.add(row) };
                    eval_null_match(
                        p.leaf_def(leaf).r#type,
                        sift_pg_store_is_table(p.store_ptr()),
                        want,
                        *view.isnull.add(row),
                        tag,
                    )
                    .map_err(|_| p.refused("value in column", leaf))
                }
                Test::Clause(test) => test.passes(p, &self.columns, Cells::Buffered(rows), row),
            }
        }
    }
    /// Marks the rows of a granule that fail in `excluded`, which gets a new array; whether one may be left. `at` are
    /// the rows of the granule that the `n` rows stand for, all of them in order without it.
    ///
    /// # Safety
    /// The slot is one of the parts, the granule one of its part, and `excluded` null or an array of `n`.
    pub(crate) unsafe fn filter(
        &self,
        p: &CScopeParts,
        slot: &CScopeSlot,
        granule: &CGranuleView,
        at: Option<&[u16]>,
        n: usize,
        excluded: &mut *const u8,
    ) -> Result<bool, SiftError> {
        // SAFETY: the caller answers for the slot, the granule and the array.
        unsafe {
            let before = (!excluded.is_null()).then(|| opt_slice(*excluded, n));
            let row = |i: usize| at.map_or(i, |at| at[i].into());
            let (left, failed) = match &self.test {
                &Test::Null { leaf, want } => {
                    let column = p.stored_column(slot, leaf)?;
                    if let Some(left) = eval_null_filter_chunk_fast(chunk_flags(granule, column), want) {
                        return Ok(left);
                    }
                    let chunk = OpenChunk::of(granule, column)?;
                    let (validity, tags) = (chunk.validity(), chunk.tags());
                    let valid: Vec<bool> = (0..n).map(|i| validity.is_valid(row(i))).collect();
                    let tags = tags.map(|tags| (0..n).map(|i| tags[row(i)]).collect::<Vec<u8>>());
                    let (kind, table) = (p.leaf_def(leaf).r#type, sift_pg_store_is_table(p.store_ptr()));
                    let mut failed = vec![0; n];
                    let left = apply_null_filter_rows(kind, table, want, before, &valid, tags.as_deref(), &mut failed)
                        .map_err(|_| p.refused("value in column", leaf))?;
                    (left, failed)
                }
                Test::Clause(test) => {
                    let views = self.decode(p, slot, granule, at, n)?;
                    let cells = Cells::Granule { views: &views, slot, granule };
                    let mut failed = Vec::with_capacity(n);
                    for i in 0..n {
                        let excluded = before.is_some_and(|before| before[i] != 0);
                        failed.push(u8::from(excluded || !test.passes(p, &self.columns, cells, row(i))?));
                    }
                    (true, failed)
                }
            };
            *excluded = pg_alloc_copy(&failed)?;
            Ok(left)
        }
    }
    /// The decoded columns of a granule that the clause reads, at the places of their leaves.
    ///
    /// # Safety
    /// As for [`Self::filter`].
    unsafe fn decode(
        &self,
        p: &CScopeParts,
        slot: &CScopeSlot,
        granule: &CGranuleView,
        at: Option<&[u16]>,
        n: usize,
    ) -> Result<Vec<CColView>, SiftError> {
        // SAFETY: the caller answers for the slot and the granule.
        unsafe {
            let ncols = p.f2_store().ncols.max(1) as usize;
            let (rows, at) = (i32::from((*granule.hdr).nrows), at.map_or(ptr::null(), <[u16]>::as_ptr));
            let mut views = vec![CColView::new_zeroed(); ncols];
            for leaf in self.columns.iter().flat_map(|column| column.leaf..column.leaf + column.lanes) {
                let column = p.stored_column(slot, leaf)?;
                let def = ptr::from_ref(p.leaf_def(leaf)).cast();
                views[leaf as usize] =
                    pg_try_copy(|| crate::host::sift_f2_decode_view(def, granule, column, rows, false, at, n as i32))?;
            }
            Ok(views)
        }
    }
}
/// The test of a clause that only asks whether one plain column is null.
///
/// # Safety
/// The clause is a list of expressions that reads `columns`.
unsafe fn null_test(
    p: &CScopeParts,
    clause: *const c_void,
    columns: &[ClauseColumn],
) -> Result<Option<Test>, SiftError> {
    let (mut att, mut single, mut want) = (0, 0, 0);
    // SAFETY: the caller answers for the clause.
    unsafe {
        call_host(|err| {
            storage::sift_f2s_pg_null_test(clause.cast(), &raw mut att, &raw mut single, &raw mut want, err)
        })?;
        let column = columns.iter().find(|column| single != 0 && i64::from(column.att) == att);
        Ok(column
            .filter(|column| maps::sift_f2s_plain_leaf(p.leaf_def(column.leaf)))
            .map(|column| Test::Null { leaf: column.leaf, want: want != 0 }))
    }
}
impl ClauseTest {
    /// # Safety
    /// The clause is a list of expressions on the table of the parts.
    unsafe fn of(p: &CScopeParts, clause: *const c_void) -> Result<Self, SiftError> {
        let (mut state, mut test, mut context, mut slot) =
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        // SAFETY: the caller answers for the clause, and the table is open.
        call_host(|err| unsafe {
            storage::sift_f2s_pg_create_executor_state(
                clause.cast(),
                sift_pg_sys::pg_relation_desc(p.heap.cast()).cast(),
                &raw mut state,
                &raw mut test,
                &raw mut context,
                &raw mut slot,
                err,
            )
        })?;
        Ok(Self { clause: test, context, slot })
    }
    /// # Safety
    /// The cells have the row.
    unsafe fn passes(
        &self,
        p: &CScopeParts,
        columns: &[ClauseColumn],
        cells: Cells<'_>,
        row: usize,
    ) -> Result<bool, SiftError> {
        // SAFETY: null keeps the current context, and the guard gives it back.
        let _context = unsafe { PgMcxtGuard::switch(ptr::null_mut()) };
        let (mut outer, mut passed) = (ptr::null_mut(), 0);
        // SAFETY: the executor state lives as long as the parts, and the caller answers for the cells.
        unsafe {
            call_host(|err| storage::sift_f2s_pg_exec_clear_tuple(self.slot, self.context, &raw mut outer, err))?;
            for column in columns {
                let mut lanes = [CColView::new_zeroed(); 8];
                let (granule, stored, view) = match cells {
                    Cells::Buffered(rows) => {
                        for (lane, leaf) in lanes.iter_mut().zip(column.leaf..column.leaf + column.lanes) {
                            *lane = pg_try_copy(|| crate::host::sift_f2_rowbuf_view(&*rows, leaf))?;
                        }
                        (ptr::null(), -1, lanes.as_ptr())
                    }
                    Cells::Granule { views, slot, granule } => {
                        let stored = p.stored_column(slot, column.leaf)?;
                        (ptr::from_ref(granule), stored, views[column.leaf as usize..].as_ptr())
                    }
                };
                call_host(|err| {
                    storage::sift_f2s_pg_pred_match(
                        column.att.into(),
                        column.leaf.into(),
                        stored.into(),
                        row as i64,
                        p.rel,
                        p.store_ptr(),
                        self.slot,
                        granule.cast(),
                        view.cast(),
                        err,
                    )
                })?;
            }
            call_host(|err| {
                let passed = &raw mut passed;
                storage::sift_f2s_pg_exec_store_virtual_tuple(self.slot, self.clause, self.context, outer, passed, err)
            })?;
        }
        Ok(passed != 0)
    }
}
/// The validity bits of the rows of a chunk.
enum Validity<'a> {
    None,
    All,
    Bits(&'a [u8]),
}
impl Validity<'_> {
    fn is_valid(&self, row: usize) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::Bits(bits) => bits[row / 8] >> (row % 8) & 1 != 0,
        }
    }
}
/// # Safety
/// The granule has the column.
unsafe fn chunk_flags(granule: &CGranuleView, column: i32) -> u16 {
    // SAFETY: the caller answers for the column; chunk 0 holds the row ids.
    unsafe { (*granule.hdr.add(1).cast::<CChunkRef>().add(column as usize + 1)).flags }
}
impl OpenChunk {
    /// # Safety
    /// The granule is a complete record.
    unsafe fn of(granule: &CGranuleView, column: i32) -> Result<Self, SiftError> {
        let mut chunk = CChunk::default();
        // SAFETY: the caller answers for the granule; the function checks the chunk number.
        unsafe { sift_r3_chunk_open(granule, column + 1, &mut chunk) }?;
        Ok(Self(chunk))
    }
    fn validity(&self) -> Validity<'_> {
        // SAFETY: an open chunk has its header, and one bit for each row unless all of them are valid.
        unsafe {
            if (*self.0.ref_).flags & SIFT_CHUNK_ALL_NULL != 0 {
                Validity::None
            } else if self.0.validity.is_null() {
                Validity::All
            } else {
                Validity::Bits(opt_slice(self.0.validity, (self.0.nrows.max(0) as usize).div_ceil(8)))
            }
        }
    }
    /// The exception tag of each row, `None` when the chunk has no exceptions.
    fn tags(&self) -> Option<Vec<u8>> {
        // SAFETY: the exceptions of an open chunk are complete.
        let entries = unsafe {
            let header = self.0.exc.as_ref()?;
            opt_slice(exc_entries(header), usize::from(header.n_entries))
        };
        let mut tags = vec![0; self.0.nrows.max(1) as usize];
        for entry in entries {
            if let Some(tag) = tags.get_mut(usize::from(entry.row_idx)) {
                *tag = entry.reserved;
            }
        }
        Some(tags)
    }
}
impl Drop for OpenChunk {
    fn drop(&mut self) {
        // SAFETY: this value opened the chunk.
        unsafe { sift_chunk_close(&mut self.0) }
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_mm_sort_begin(work_kb: i32, out: &mut *mut c_void) -> Result<(), sift_host::SiftError> {
    {
        sift_pg_base::guard::call_host(|err| {
            let mut a_p0 = ptr::null_mut();
            unsafe {
                let st = storage::sift_f2s_pg_tuplesort_begin_datum(i64::from(work_kb), &raw mut a_p0, err);
                *out = a_p0.cast();
                st
            }
        })
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_mm_sort_put_rec(sort: *mut c_void, m: *const CSiftScopeMapMeasure, cnt: u64) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { storage::sift_f2s_pg_scope_note_map_sort_put(sort.cast(), m as *mut _, cnt, err) });
}
/// Sorts what was put in, and ends the sort: the measures and how many rows each has.
///
/// # Safety
/// The sort is one of [`sift_pg_mm_sort_begin`], which nothing uses after this.
pub(crate) unsafe fn finish_map_sort(sort: *mut c_void) -> Result<(Vec<CSiftScopeMapMeasure>, Vec<u64>), SiftError> {
    // SAFETY: the caller answers for the sort.
    unsafe {
        call_host(|err| storage::sift_f2s_pg_tuplesort_performsort(sort.cast(), err))?;
        let (mut measures, mut rows) = (Vec::with_capacity(64), Vec::with_capacity(64));
        loop {
            let (mut measure, mut more, mut count) = (CSiftScopeMapMeasure::new_zeroed(), 0, 0);
            call_host(|err| {
                let to = (&raw mut measure).cast();
                storage::sift_f2s_pg_tuplesort_getdatum(sort.cast(), to, &raw mut more, &raw mut count, err)
            })?;
            if more == 0 {
                break;
            }
            measures.push(measure);
            rows.push(count);
        }
        call_host(|err| storage::sift_f2s_pg_tuplesort_end(sort.cast(), err))?;
        Ok((measures, rows))
    }
}
