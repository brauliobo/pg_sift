//! Writes rows of a table into column segments.
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::dml::c_prims::{mcxt_create_default, mcxt_create_small, mcxt_reset};
use crate::dml::core_fetch::rec_tuple;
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
use sift_abi::{HostMemCtx, HostRel, HostTableState, HostWriteTarget, PgTupleDesc};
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
    ///
    /// # Safety
    /// `rel` stays open, and its `layout` and `parent` live, as long as this value.
    pub(crate) unsafe fn new(
        rel: *mut HostRel,
        layout: *const CSiftTblLayout,
        parent: *mut HostMemCtx,
    ) -> Result<Self, SiftError> {
        let desc = crate::table::f2::leaf_fast::relation_desc(rel).cast();
        let natts = (crate::table::f2::leaf_fast::natts(desc)? as usize).max(1);
        let cx = unsafe { mcxt_create_small(parent, c"sift_table row") }?;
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
        mcxt_reset(self.cx)?;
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
        // SAFETY: `self.layout` stays live for the lifetime of this `RowShredder`.
        each(&mut row_in_rs(unsafe { &*self.layout }, self.desc, tid, row.values, row.nulls)?)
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
    ///
    /// # Safety
    /// `rel` stays open, with `st` as its state, as long as this value.
    pub(crate) unsafe fn new(rel: *mut HostRel, st: *mut HostTableState, spec: SealSpec) -> Result<Self, SiftError> {
        let cx = mcxt_create_default(ptr::null_mut())?;
        // SAFETY: the context was just made; the caller keeps the promises about `rel`.
        unsafe {
            let own = PgMemCtx::from_owned(cx);
            Self::build(rel, st, cx, spec).map(|sealer| Self { _own: own, ..sealer })
        }
    }
    /// Leaves its memory to `parent`.
    ///
    /// # Safety
    /// As for [`Self::new`], and `parent` lives as long as this value.
    pub(crate) unsafe fn within(
        rel: *mut HostRel,
        st: *mut HostTableState,
        parent: *mut HostMemCtx,
        spec: SealSpec,
    ) -> Result<Self, SiftError> {
        // SAFETY: the caller keeps the promises.
        unsafe { Self::build(rel, st, mcxt_create_default(parent)?, spec) }
    }
    unsafe fn build(
        rel: *mut HostRel,
        st: *mut HostTableState,
        cx: *mut HostMemCtx,
        spec: SealSpec,
    ) -> Result<Self, SiftError> {
        let layout = layout_of_rs(rel, st)?;
        // SAFETY: the context is new and the state of the table keeps its layout.
        let (_cx, rows, schema) =
            unsafe { (PgMcxtGuard::switch(cx), RowShredder::new(rel, layout, cx)?, (*layout).schema) };
        Ok(Self {
            rel,
            layout,
            policy: layout_policy_rs(rel, layout.cast())?,
            cx,
            rows,
            batch: host::batch_create(cx, schema.cast())?.cast(),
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
    pub(crate) const fn layout(&self) -> *const CSiftTblLayout {
        self.layout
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
        cbatch_reset(self.batch, u64::from(sb))
    }
    /// Adds the row `tid` to the superblock.
    pub(crate) fn add(
        &mut self,
        tid: CItemPointerData,
        source: RowSource<'_>,
        version: Option<RowVersion>,
    ) -> Result<(), SiftError> {
        let batch = self.batch;
        self.pending = true;
        self.rows.with_row(tid, source, |row| push(batch, row, version))
    }
    pub(crate) fn add_row(&mut self, row: &mut SiftColRowC) -> Result<(), SiftError> {
        self.pending = true;
        push(self.batch, row, None)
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
        colw_add(open.writer, self.batch)
    }
    fn open_segment(&self) -> Result<SegmentWriter, SiftError> {
        // SAFETY: the state of the table keeps its layout.
        let schema = unsafe { (*self.layout).schema };
        let target = host::write_begin(self.rel, 1)?;
        host::write_expect(target.cast(), self.spec.expect)?;
        // SAFETY: the relation is open.
        let generation = unsafe { sift_store_new_gen(self.rel) };
        let format = i64::from(tbl_col_format_rs(self.spec.vers));
        let budget = self.spec.budget;
        let writer = colw_begin(format, target, schema.cast(), self.policy, self.cx, generation, budget)?;
        let mut spec = SiftCPaggSpecC::new_zeroed();
        // SAFETY: `self.rel` is open and `schema` belongs to `self.layout`.
        pagg_spec(unsafe { &*self.rel }, unsafe { &*schema.cast() }, &mut spec)?;
        colw_set_preagg(writer, (&raw const spec).cast())?;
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
        colw_finish(open.writer, (&raw mut seg).cast())?;
        host::write_finish(open.target)?;
        Ok(Some(seg))
    }
}
fn push(batch: *mut SiftColBatchC, row: &mut SiftColRowC, version: Option<RowVersion>) -> Result<(), SiftError> {
    let row = ptr::from_mut(row).cast();
    match version {
        Some((xmin, cmin)) => host::batch_version(batch.cast(), row, xmin, cmin),
        None => host::batch_add(batch.cast(), row),
    }
}
