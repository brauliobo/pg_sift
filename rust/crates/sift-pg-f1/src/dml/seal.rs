//! Writes rows of a table into column segments.
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::dml::c_prims::{mcxt_create_default, mcxt_create_small, mcxt_reset};
use crate::dml::core_fetch::rec_tuple;
use crate::dml::core_orch::F1TblRel;
use crate::dml::datum_io::row_in_rs;
use crate::dml::heap_tuple::TupleRef;
use crate::dml::leaf::CSiftTblLayout;
use crate::dml::seg_layout::{layout_of_rs, layout_policy_rs, pagg_spec, tbl_col_format_rs};
use crate::dml::stor_direct::{cbatch_reset, colw_add, colw_begin, colw_finish, colw_set_preagg};
use crate::pagg::types::SiftCPaggSpecC;
use crate::seg_write::ColSegWriter;
use crate::seg_write::types::sift_colw_full;
use crate::store::entry::sift_store_new_gen;
use crate::store::types::CSiftSegEntry;
use crate::table::f2::pg as host;
use core::ffi::c_void;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel, HostWriteTarget, PgTupleDesc};
use sift_host::SiftError;
use sift_pg_base::pg::pages::PgPages;
use sift_pg_base::pg::{PgMcxtGuard, PgMemCtx};
use sift_pg_base::zero::FromZeros;
use sift_table_f1::wbuf::PageRec;
/// The transaction and the command that wrote a row.
pub(crate) type RowVersion = (u32, u32);
/// Where the values of a row come from.
#[derive(Copy, Clone, Debug)]
pub(crate) enum RowSource<'a> {
    Tuple(TupleRef<'a>),
    Stored { pages: &'a PgPages<'a>, rec: PageRec<'a>, generation: u64, key: u64 },
    Values(RowDatums<'a>),
}
/// The values of a row in the order of the columns of its table.
#[derive(Copy, Clone, Debug)]
pub(crate) struct RowDatums<'a> {
    values: &'a [usize],
    nulls: &'a [bool],
}
impl<'a> RowDatums<'a> {
    /// # Safety
    /// A value that is not null is a datum of its column, and lives for the lifetime.
    pub(crate) const unsafe fn new(values: &'a [usize], nulls: &'a [bool]) -> Self {
        Self { values, nulls }
    }
    pub(crate) const fn slices(self) -> (&'a [usize], &'a [bool]) {
        (self.values, self.nulls)
    }
}
/// Turns rows of a table into rows of a column batch, in a memory context that is emptied after each.
#[derive(Debug)]
pub(crate) struct RowShredder {
    layout: *const CSiftTblLayout,
    desc: *mut PgTupleDesc,
    cx: *mut HostMemCtx,
    values: Vec<usize>,
    nulls: Vec<bool>,
}
impl RowShredder {
    /// The context of the rows belongs to `parent`.
    pub(crate) fn new(rel: &HostRel, layout: &CSiftTblLayout, parent: &HostMemCtx) -> Result<Self, SiftError> {
        let desc = crate::table::f2::leaf_fast::relation_desc(rel.as_ptr()).cast();
        let natts = (crate::table::f2::leaf_fast::natts(desc)? as usize).max(1);
        // SAFETY: `parent` is a live PostgreSQL memory context.
        let cx = unsafe { mcxt_create_small(parent.as_ptr(), c"sift_table row") }?;
        Ok(Self { layout, desc, cx, values: vec![0; natts], nulls: vec![false; natts] })
    }
    /// Shows the row `tid` to `each`. What it points to is gone when this returns.
    pub(crate) fn with_row(
        &mut self,
        tid: CItemPointerData,
        source: RowSource<'_>,
        each: impl FnOnce(&mut SiftColRowC) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let shown = self.show(tid, source, each);
        // SAFETY: `self.cx` is owned by this `RowShredder`.
        mcxt_reset(unsafe { self.cx.as_ref() })?;
        shown
    }
    fn show(
        &mut self,
        tid: CItemPointerData,
        source: RowSource<'_>,
        each: impl FnOnce(&mut SiftColRowC) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        // SAFETY: the context lives as long as its parent, which outlives this value.
        let _cx = unsafe { PgMcxtGuard::switch(self.cx) };
        let stored = match source {
            RowSource::Stored { pages, rec, generation, key } => Some(rec_tuple(pages, &rec, generation, key)?),
            _ => None,
        };
        let tuple = match source {
            RowSource::Tuple(tuple) => Some(tuple),
            _ => stored.as_ref().map(|t| t.as_ref()),
        };
        if let Some(tuple) = tuple {
            let (values, nulls) = (self.values.as_mut_ptr().cast(), self.nulls.as_mut_ptr().cast());
            crate::table::f2::tuple::deform_heap(tuple.as_ptr().cast(), self.desc, values, nulls)?;
        }
        let row = match source {
            RowSource::Values(row) => row,
            _ => RowDatums { values: &self.values, nulls: &self.nulls },
        };
        // SAFETY: `self.layout` and `self.desc` stay live for the lifetime of this `RowShredder`.
        let (layout, desc) = unsafe { (&*self.layout, &*self.desc) };
        each(&mut row_in_rs(layout, desc, tid, row)?)
    }
}
/// What a [`Sealer`] writes.
#[derive(Copy, Clone, Debug)]
pub(crate) struct SealSpec {
    /// Rows keep the version that wrote them.
    pub(crate) vers: bool,
    /// Bytes of the segment, as far as known.
    pub(crate) expect: u64,
    pub(crate) budget: usize,
}
#[derive(Copy, Clone, Debug)]
struct SegmentWriter {
    target: *mut HostWriteTarget,
    writer: *mut ColSegWriter,
}
/// Gathers the rows of one superblock after the other and writes them into segments.
#[derive(Debug)]
pub(crate) struct Sealer {
    rel: *mut HostRel,
    layout: *const CSiftTblLayout,
    policy: *const c_void,
    cx: *mut HostMemCtx,
    rows: RowShredder,
    batch: *mut SiftColBatchC,
    pending: bool,
    open: Option<SegmentWriter>,
    spec: SealSpec,
    _own: Option<PgMemCtx<'static>>,
}
impl Sealer {
    /// Frees all its memory when dropped.
    pub(crate) fn new(rel: &HostRel, st: &F1TblRel, spec: SealSpec) -> Result<Self, SiftError> {
        let cx = mcxt_create_default(None)?;
        // SAFETY: the context was just created and is owned by the returned `Sealer`.
        let (own, cx_ref) = unsafe { (PgMemCtx::from_owned(cx), &*cx) };
        Self::build(rel, st, cx_ref, spec).map(|sealer| Self { _own: own, ..sealer })
    }
    /// Leaves its memory to `parent`.
    pub(crate) fn within(rel: &HostRel, st: &F1TblRel, parent: &HostMemCtx, spec: SealSpec) -> Result<Self, SiftError> {
        let cx = mcxt_create_default(Some(parent))?;
        // SAFETY: `cx` was just allocated under `parent`.
        Self::build(rel, st, unsafe { &*cx }, spec)
    }
    fn build(rel: &HostRel, st: &F1TblRel, cx: &HostMemCtx, spec: SealSpec) -> Result<Self, SiftError> {
        let layout = layout_of_rs(rel, st)?;
        // SAFETY: `cx` is a live memory context.
        let _cx = unsafe { PgMcxtGuard::switch(cx.as_ptr()) };
        let rows = RowShredder::new(rel, layout, cx)?;
        Ok(Self {
            rel: rel.as_ptr(),
            layout,
            policy: layout_policy_rs(rel, layout)?,
            cx: cx.as_ptr(),
            rows,
            batch: host::batch_create(cx.as_ptr(), layout.schema.cast())?.cast(),
            pending: false,
            open: None,
            spec,
            _own: None,
        })
    }
    /// Goes on with the same relation, opened again.
    pub(crate) fn reopened(&mut self, rel: &HostRel) {
        let rel_ptr = ptr::from_ref(rel).cast_mut();
        self.rel = rel_ptr;
        self.rows.desc = crate::table::f2::leaf_fast::relation_desc(rel_ptr).cast();
    }
    pub(crate) fn layout(&self) -> &CSiftTblLayout {
        // SAFETY: the table state keeps its layout live for the lifetime of this `Sealer`.
        unsafe { &*self.layout }
    }
    /// Makes the memory of the writer current until the guard goes.
    pub(crate) fn enter(&self) -> PgMcxtGuard {
        // SAFETY: the context goes with this value or its parent, after every guard of a caller.
        unsafe { PgMcxtGuard::switch(self.cx) }
    }
    pub(crate) const fn is_open(&self) -> bool {
        self.open.is_some()
    }
    /// The open segment holds as many rows as it should.
    pub(crate) fn is_full(&self) -> bool {
        // SAFETY: the writer is open and nobody else uses it.
        self.open.is_some_and(|open| unsafe { sift_colw_full(open.writer) })
    }
    pub(crate) fn begin_superblock(&mut self, sb: u32) -> Result<(), SiftError> {
        self.flush()?;
        // SAFETY: the sealer owns the batch.
        cbatch_reset(unsafe { &mut *self.batch }, u64::from(sb))
    }
    /// Adds the row `tid` to the superblock.
    pub(crate) fn add(
        &mut self,
        tid: CItemPointerData,
        source: RowSource<'_>,
        version: Option<RowVersion>,
    ) -> Result<(), SiftError> {
        // SAFETY: `self.batch` is owned by `self` and lives in `self.cx`.
        let batch = unsafe { &mut *self.batch };
        self.pending = true;
        self.rows.with_row(tid, source, |row| push(batch, row, version))
    }
    pub(crate) fn add_row(&mut self, row: &mut SiftColRowC) -> Result<(), SiftError> {
        // SAFETY: `self.batch` is owned by `self` and lives in `self.cx`.
        let batch = unsafe { &mut *self.batch };
        self.pending = true;
        push(batch, row, None)
    }
    /// Writes the rows of the superblock.
    pub(crate) fn flush(&mut self) -> Result<(), SiftError> {
        if !core::mem::take(&mut self.pending) {
            return Ok(());
        }
        let _cx = self.enter();
        let open = match self.open {
            Some(open) => open,
            None => self.open_segment()?,
        };
        self.open = Some(open);
        // SAFETY: both allocations belong to the active sealer.
        unsafe { colw_add(&mut *open.writer, &*self.batch) }
    }
    fn open_segment(&self) -> Result<SegmentWriter, SiftError> {
        // SAFETY: `self.rel` is open and `self.layout` owns a live `SiftColSchema`.
        let (rel_ref, schema, generation) = unsafe {
            let schema: &crate::table::col::api::SiftColSchema = &*(*self.layout).schema.cast();
            (&*self.rel, schema, sift_store_new_gen(self.rel))
        };
        let target = host::write_begin(self.rel, 1)?;
        host::write_expect(target.cast(), self.spec.expect)?;
        let format = i64::from(tbl_col_format_rs(self.spec.vers));
        let budget = self.spec.budget;
        // SAFETY: the open target, policy and context outlive the writer.
        let writer = unsafe {
            colw_begin(
                format,
                &*target,
                schema,
                self.policy.cast::<crate::table::col::dict_ser::SiftCcPolicyC>().as_ref(),
                &*self.cx,
                generation,
                budget,
            )?
        };
        let mut spec = SiftCPaggSpecC::new_zeroed();
        pagg_spec(rel_ref, schema, &mut spec)?;
        // SAFETY: this is the new writer returned above.
        colw_set_preagg(unsafe { &mut *writer }, &spec)?;
        Ok(SegmentWriter { target, writer })
    }
    /// Writes what is pending and completes the open segment, when there is one.
    pub(crate) fn finish(&mut self) -> Result<Option<CSiftSegEntry>, SiftError> {
        self.flush()?;
        let Some(open) = self.open.take() else {
            return Ok(None);
        };
        let _cx = self.enter();
        let mut seg = CSiftSegEntry::default();
        // SAFETY: taking the writer out of the sealer grants exclusive access.
        colw_finish(unsafe { &mut *open.writer }, &mut seg)?;
        host::write_finish(open.target)?;
        Ok(Some(seg))
    }
}
fn push(batch: &mut SiftColBatchC, row: &mut SiftColRowC, version: Option<RowVersion>) -> Result<(), SiftError> {
    let (batch, row) = (ptr::from_mut(batch).cast(), ptr::from_mut(row).cast());
    match version {
        Some((xmin, cmin)) => host::batch_version(batch, row, xmin, cmin),
        None => host::batch_add(batch, row),
    }
}
