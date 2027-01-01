use crate::abi::vec::CSiftVec;
use crate::common::vec_int_at;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::leaf::spill_stream::sift_r3_rw_spec_nvec;
use crate::pipe::stream_exec::CSiftAggFifo;
use crate::spill::group::SetIndex;
use crate::spill::group_abi::{aggk_hash1, sift_agg_genkeys_is, sift_r3_sp_agg_class, states_spill_impl};
use crate::spill::group_ops::sift_rs_group_spill_all;
use crate::spill::key_sort::SpillKeySort;
use crate::spill::set::SpillPartitions;
use crate::views::VecView;
use core::ptr;
use sift_abi::HostSlot;
use sift_abi::agg::{SAGG_C_TEXT, SAGG_MAX, SAGG_MIN, SVEC_DATUM, SVEC_DICT32, SVEC_STRVIEW};
use sift_agg_exec::spilled_rows::{Cell, ColumnKind, RowBatch, RowWriter, Spread, must_sort};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_base::sys::pg::{DatumGetPointer, VARATT_IS_EXTERNAL, VARSIZE_ANY, pfree, pg_detoast_datum, varlena};
const AGGA_SUM_F64_ROW: i32 = 6;
/// Files that rows were spread over, of which those before `next` are used up.
#[derive(Debug)]
pub(super) struct Level {
    files: SpillPartitions,
    next: u32,
    level: u32,
    /// How many rows were spread over the files.
    rows: u64,
}
/// A file of a [`Level`] whose rows come next.
#[derive(Debug)]
pub(super) struct RowFile {
    from: Level,
    part: u32,
}
impl RowFile {
    pub fn must_sort(&self) -> bool {
        must_sort(self.from.level, self.from.files.records(self.part), self.from.rows)
    }
    /// Starts to read. The records are the hash of the key and what `RowWriter` wrote.
    pub fn open(&mut self) -> Result<&mut SpillPartitions, SiftError> {
        self.from.files.read(self.part)?;
        Ok(&mut self.from.files)
    }
}
/// The groups that wait until it is known that no row raises an error.
#[derive(Debug)]
struct HeldGroups {
    fifo: CSiftAggFifo,
    slot: *mut HostSlot,
}
/// Rows of groups that had no room, in files. Once the groups are out, the rows of a file are read as input again,
/// and those that still have no room are spread over the next files.
#[derive(Debug, Default)]
pub struct SpilledRows {
    spread: Spread,
    writer: RowWriter,
    out: Option<SpillPartitions>,
    level: u32,
    /// How many rows the current input had, unless it is the first.
    input: Option<u64>,
    waiting: Vec<Level>,
    pub(super) batch: RowBatch,
    /// The rows of a file that spreading does not split. `sorting` holds while a caller has taken it out.
    pub(super) sort: Option<SpillKeySort>,
    pub(super) sorting: bool,
    puts: u64,
    bytes: u64,
    frozen_text_cap: u64,
    /// Known after the first group was asked for.
    held: Option<Option<HeldGroups>>,
}
impl SpilledRows {
    fn new(columns: usize, budget: Option<u64>) -> Self {
        Self { spread: Spread::new(budget), batch: RowBatch::new(columns, budget), ..Self::default() }
    }
    /// # Safety
    /// Each column is null or a vector with a value for `row`.
    unsafe fn put<'v>(
        &mut self,
        set: u16,
        columns: impl Iterator<Item = &'v *const CSiftVec>,
        row: usize,
        hash: u64,
    ) -> Result<(), SiftError> {
        self.writer.start(set);
        for &column in columns {
            // SAFETY: the caller passes vectors that have the row.
            unsafe { put_cell(&mut self.writer, column.as_ref(), row)? };
        }
        let Spread { files, buffer } = self.spread;
        let out = match &mut self.out {
            Some(out) => out,
            none => none.insert(SpillPartitions::with_stage(files, buffer)?),
        };
        out.put(self.spread.file(hash, self.level), hash, self.writer.finish()?)
    }
    /// Lets the rows that were put last be read next.
    pub(super) fn seal(&mut self) -> Result<(), SiftError> {
        let Some(mut files) = self.out.take() else { return Ok(()) };
        files.flush()?;
        let rows = files.total_records();
        self.puts += rows;
        self.bytes += files.total_bytes();
        self.waiting.push(Level { files, next: 0, level: self.level + 1, rows: self.input.unwrap_or(rows) });
        Ok(())
    }
    pub(super) fn next_file(&mut self) -> Option<RowFile> {
        while let Some(mut from) = self.waiting.pop() {
            if let Some(part) = (from.next..from.files.nparts()).find(|&part| from.files.records(part) > 0) {
                from.next = part + 1;
                return Some(RowFile { from, part });
            }
        }
        None
    }
    /// The rows that are put from now on come from `file`.
    pub(super) fn set_input(&mut self, file: &RowFile) {
        (self.level, self.input) = (file.from.level, Some(file.from.files.records(file.part)));
    }
    /// Removes a file whose rows were read.
    pub(super) fn finish_file(&mut self, RowFile { mut from, part }: RowFile) {
        from.files.drop_part(part);
        self.waiting.push(from);
    }
    /// Whether files or sorted rows wait.
    pub(super) fn has_more(&self) -> bool {
        let is_left = |from: &Level| (from.next..from.files.nparts()).any(|part| from.files.records(part) > 0);
        self.out.is_some() || self.sorting || self.waiting.iter().any(is_left)
    }
}
/// # Safety
/// Nothing else borrows `g`'s spilled rows.
unsafe fn rows_of(g: &CSiftAggGroup) -> Option<&SpilledRows> {
    // SAFETY: only `ensure_rows` sets the pointer, to a value that lives as long as the group.
    unsafe { g.rows.cast::<SpilledRows>().as_ref() }
}
pub(super) unsafe fn rows_mut(g: &mut CSiftAggGroup) -> Option<&mut SpilledRows> {
    unsafe { g.rows.cast::<SpilledRows>().as_mut() }
}
unsafe fn ensure_rows(g: &mut CSiftAggGroup) -> Result<(), SiftError> {
    unsafe {
        if !g.rows.is_null() {
            return Ok(());
        }
        let (nsets, spec) = (g.nsets(), &*g.spec);
        if nsets > i32::from(u16::MAX) {
            return Err(SiftError::invariant(format!("agg group rows: {nsets} grouping sets exceeds uint16")));
        }
        let columns = spec.keys.len() + sift_r3_rw_spec_nvec(&*g.spec);
        let budget = Some(g.budget).filter(|&budget| budget != u64::MAX);
        let owned = McxtRef::from_raw(g.cx).own(SpilledRows::new(columns, budget))?;
        let rows = owned.into_mut().ok_or_else(|| SiftError::invariant("new spilled rows are gone"))?;
        g.rows = ptr::from_mut(rows).cast();
        Ok(())
    }
}
/// # Safety
/// The vector has a value for `row`.
unsafe fn put_cell(to: &mut RowWriter, column: Option<&CSiftVec>, row: usize) -> Result<(), SiftError> {
    let Some(v) = column else { return to.put(None) };
    // SAFETY: the vector has `row + 1` values.
    let values = unsafe { VecView::with_len(v, row + 1) };
    let is_text = matches!(v.ty(), SVEC_STRVIEW | SVEC_DICT32);
    let mut kind =
        ColumnKind { vtype: if is_text { SVEC_STRVIEW } else { v.ty() }, scale: v.scale, ..ColumnKind::default() };
    if kind.vtype == SVEC_DATUM {
        (kind.typid, kind.typlen, kind.typbyval) = (v.typid, v.typlen, v.typbyval);
    }
    let cell = Cell { kind, value: None, nan: values.is_nan(row) };
    if !values.is_valid(row) {
        return to.put(Some(cell));
    }
    if is_text {
        return to.put(Some(Cell { value: Some(values.str_at(row)), ..cell }));
    }
    // SAFETY: the value is there, and has the type that the vector says.
    unsafe {
        if kind.vtype == SVEC_DATUM && !kind.typbyval {
            return put_stored(to, cell, values.usizes()[row]);
        }
        let width = kind.width();
        to.put(Some(Cell { value: Some(opt_slice(v.data_mut_ptr().add(row * width), width)), ..cell }))
    }
}
/// Puts a value that its datum points to. A value that lies in a TOAST table is read from there.
///
/// # Safety
/// `datum` is a live value of the type in `cell`.
unsafe fn put_stored(to: &mut RowWriter, cell: Cell<'_>, datum: usize) -> Result<(), SiftError> {
    let stored = DatumGetPointer::<varlena>(datum);
    let typlen = cell.kind.typlen;
    // SAFETY: the value is live, and `typlen` tells how long it is.
    unsafe {
        let is_apart = typlen == -1 && VARATT_IS_EXTERNAL(stored.cast());
        let value = if is_apart { guard(|| pg_detoast_datum(stored))? } else { stored };
        let len = match typlen {
            -1 => VARSIZE_ANY(value.cast()),
            -2 => sift_pg_base::cstr::cstr_bytes_with_nul(value.cast()).len(),
            len => len as usize,
        };
        let put = to.put(Some(Cell { value: Some(opt_slice(value.cast(), len)), ..cell }));
        if is_apart {
            guard(|| pfree(value.cast()))?;
        }
        put
    }
}
pub unsafe fn sift_rs_group_rows_stats(g: &CSiftAggGroup, puts: &mut u64, bytes: &mut u64) {
    let Some(rows) = (unsafe { rows_of(g) }) else { return };
    let (records, size) = rows.out.as_ref().map_or((0, 0), |out| (out.total_records(), out.total_bytes()));
    *puts += rows.puts + records;
    *bytes += rows.bytes + size;
}
unsafe fn rows_key_hash(g: &CSiftAggGroup, set: &CAggSet, keys: &[*const CSiftVec], row: usize) -> u64 {
    unsafe {
        let kidx = &set.kidx[..set.nk.max(0) as usize];
        let is_generated = |k: i32| !g.gkeys.is_null() && sift_agg_genkeys_is(g.gkeys, k);
        let view = |k: i32| VecView::with_len(&*keys[k as usize], row + 1);
        let is_null = |k: i32| !view(k).is_valid(row) && !(is_generated(k) && view(k).is_nan(row));
        let nulls = kidx.iter().enumerate().fold(0u64, |nulls, (i, &k)| nulls | u64::from(is_null(k)) << i);
        let mut hash = aggk_hash1(nulls);
        for (_, &k) in kidx.iter().enumerate().filter(|(i, _)| nulls >> i & 1 == 0) {
            let v = view(k);
            let of_key = if is_generated(k) {
                u64::from(crate::host::sift_agg_genkeys_vec_hash(g.gkeys, k, v.raw(), row as u16))
            } else if matches!(v.ty(), SVEC_STRVIEW | SVEC_DICT32) {
                let text = v.str_at(row);
                crate::vexpr::agg_kern::sift_aggk_hash_bytes(text.as_ptr().cast(), text.len() as u32)
            } else {
                aggk_hash1(vec_int_at(v.raw(), row) as u64)
            };
            hash = aggk_hash1(hash ^ of_key);
        }
        hash
    }
}
#[derive(Debug, Clone, Copy)]
pub enum GroupHashes {
    Inline,
    Wide,
}
pub unsafe fn sift_rs_group_rows_split(
    g: &mut CSiftAggGroup,
    set: &CAggSet,
    keyvec: *const *const CSiftVec,
    argvec: *const *const CSiftVec,
    source: Option<GroupHashes>,
    n: u16,
) -> Result<u16, SiftError> {
    unsafe {
        let rows = g
            .rows
            .cast::<SpilledRows>()
            .as_mut()
            .ok_or_else(|| SiftError::invariant("a frozen group has no spilled rows"))?;
        let keys = opt_slice(keyvec, (&*g.spec).keys.len());
        let arguments = opt_slice(argvec, sift_r3_rw_spec_nvec(&*g.spec));
        let hashes = match source {
            Some(GroupHashes::Inline) => &g.hash[..usize::from(n)],
            Some(GroupHashes::Wide) => opt_slice(g.wb.hash, usize::from(n)),
            None => &[],
        };
        let set_index = ptr::from_ref(set).offset_from(g.set_ptr(0)) as u16;
        let mut kept = 0u16;
        for k in 0..usize::from(n) {
            let row = g.sel[k];
            if !g.slots[k].is_null() {
                (g.sel[usize::from(kept)], g.slots[usize::from(kept)]) = (row, g.slots[k]);
                kept += 1;
                continue;
            }
            let prepare = core::mem::replace(&mut g.row_prepare, ptr::null());
            if !prepare.is_null() {
                let run: unsafe extern "C" fn(*mut core::ffi::c_void) = crate::abi::pg_leaves::fn_ptr(prepare.cast());
                crate::leaf::direct::try_pg(|| run(g.row_prepare_arg.cast()))?;
            }
            let row = usize::from(row);
            let hash = match hashes.get(k) {
                Some(&hash) if g.gkeys.is_null() => hash,
                _ => rows_key_hash(g, set, keys, row),
            };
            rows.put(set_index, keys.iter().chain(arguments), row, hash)?;
        }
        Ok(kept)
    }
}
pub fn group_can_freeze(g: &CSiftAggGroup) -> bool {
    g.sets().iter().any(|s| s.nk > 0)
}
pub unsafe fn group_rows_cheaper(g: &CSiftAggGroup) -> bool {
    unsafe {
        let mut slots = g.r#gen.is_null()
            && g.gkeys.is_null()
            && !(g.may_overflow && states_spill_impl(g))
            && g.ndist() == 0
            && !g.spilled
            && g.fold < 0
            && g.sets()[0].tlht.is_null();
        let (mut row_order, spec) = (false, &*g.spec);
        for call in &*spec.calls {
            if !slots {
                break;
            }
            let is_text_mm = matches!(call.kind, SAGG_MIN | SAGG_MAX)
                && sift_r3_sp_agg_class(call.arg.typid) == (SAGG_C_TEXT as i32);
            slots = !is_text_mm;
            row_order |= crate::abi::inline::group_acc_op(call) as i32 == AGGA_SUM_F64_ROW;
        }
        let rows_only = spec.ext.is_null()
            && crate::gpu::settings::mode() == crate::consts::SIFT_GPU_OFF
            && (row_order || crate::host::sift_par_pool_threads() < 2);
        slots && !g.merge_cells && rows_only && group_can_freeze(g)
    }
}
pub(crate) unsafe fn native_group_freeze(g: &mut CSiftAggGroup) -> Result<(), SiftError> {
    unsafe {
        crate::leaf::grp_compact::group_sets_unfold_rs(g)?;
        ensure_rows(g)?;
        for s in 0..g.nsets().max(0) as usize {
            let set = g.set_ptr(s);
            if (*set).nk > 0 {
                crate::leaf::grp_compact::native_group_compact_flush(g, SetIndex::at(s as u32), false)?;
                (*set).frozen = true;
                (*set).ht.set_lock_at((*set).ht.count().max(1));
            }
        }
        let cap = g.tx.cap;
        rows_mut(g).ok_or_else(|| SiftError::invariant("frozen rows disappeared"))?.frozen_text_cap = cap;
        g.frozen = true;
        Ok(())
    }
}
pub(super) fn rows_unlock(g: &mut CSiftAggGroup) {
    for set in g.sets_mut() {
        set.frozen = false;
        set.ht.set_lock_at(0);
    }
    g.frozen = false;
}
pub(super) unsafe fn rows_spill_if_grown(g: &mut CSiftAggGroup) -> Result<(), SiftError> {
    unsafe {
        if g.own_recs && rows_of(g).is_some_and(|rows| g.tx.cap > rows.frozen_text_cap) {
            rows_unlock(g);
            sift_rs_group_spill_all(g)?;
        }
        Ok(())
    }
}
pub unsafe fn group_rows_sorting(g: &CSiftAggGroup) -> bool {
    unsafe { rows_of(g) }.is_some_and(|rows| rows.sorting)
}
/// Whether the groups are held back. The first call decides, and holds them.
pub unsafe fn sift_rs_group_rows_hold(
    g: &mut CSiftAggGroup,
    values: *mut usize,
    isnull: *mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let may_raise = !g.r#gen.is_null() || g.may_overflow || g.merge_raises;
        let Some(rows) = rows_mut(g) else { return Ok(false) };
        if let Some(held) = &rows.held {
            return Ok(held.is_some());
        }
        if !may_raise || !rows.has_more() {
            rows.held = Some(None);
            return Ok(false);
        }
        let mut fifo = CSiftAggFifo { row_cx: ptr::null_mut(), store: ptr::null_mut() };
        let mut slot = ptr::null_mut();
        crate::guard::call_host(|err| {
            crate::leaf::leaves::sift_pg_rw_fifo(
                ptr::from_mut(g).cast(),
                g.cx.cast(),
                ptr::from_mut(&mut fifo).cast(),
                values.cast(),
                isnull,
                &mut slot,
                0,
                &mut 0,
                err,
            )
        })?;
        if let Some(rows) = rows_mut(g) {
            rows.held = Some(Some(HeldGroups { fifo, slot }));
        }
        Ok(true)
    }
}
pub unsafe fn sift_rs_group_rows_held_next(
    g: &mut CSiftAggGroup,
    values: *mut usize,
    isnull: *mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(held) = rows_mut(g).and_then(|rows| rows.held.as_mut()?.as_mut()) else { return Ok(false) };
        let mut found = 0;
        crate::guard::call_host(|err| {
            crate::leaf::leaves::sift_pg_rw_fifo(
                ptr::from_mut(&mut held.fifo).cast(),
                held.slot.cast(),
                values.cast(),
                isnull.cast(),
                ptr::null_mut(),
                &mut ptr::null_mut(),
                1,
                &mut found,
                err,
            )
        })?;
        Ok(found != 0)
    }
}
pub unsafe fn sift_rs_group_rows_free(g: &mut CSiftAggGroup) -> Result<(), SiftError> {
    unsafe {
        let Some(rows) = rows_mut(g).map(core::mem::take) else { return Ok(()) };
        g.rows = ptr::null_mut();
        if let Some(sort) = rows.sort {
            sort.end()?;
        }
        if let Some(Some(mut held)) = rows.held {
            crate::leaf::spill_stream::sift_r3_rw_free_held(&*held.slot, &mut held.fifo)?;
        }
        Ok(())
    }
}
