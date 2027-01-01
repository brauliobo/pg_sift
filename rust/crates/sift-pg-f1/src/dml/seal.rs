//! Writes rows of a table into column segments.
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::dml::c_prims::{default_mcxt, small_mcxt};
use crate::dml::core_fetch::rec_tuple;
use crate::dml::core_orch::F1TblRel;
use crate::dml::datum_io::row_in_rs;
use crate::dml::heap_tuple::TupleRef;
use crate::dml::seg_layout::TableLayout;
use crate::dml::seg_layout::{layout_of_rs, layout_policy_rs, pagg_spec, tbl_col_format_rs};
use crate::dml::stor_direct::{cbatch_reset, colw_add, colw_begin, colw_finish};
use crate::pagg::types::SiftCPaggSpecC;
use crate::seg_write::ColSegWriter;
use crate::seg_write::sift_rs_colw_set_preagg;
use crate::seg_write::types::sift_colw_full;
use crate::store::entry::sift_store_new_gen;
use crate::store::types::CSiftSegEntry;
use crate::table::col::dict_ser::SiftCcPolicyC;
use crate::table::f2::pg as host;
use core::ptr::{self, NonNull};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostRel, HostWriteTarget, PgTupleDesc};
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
    cx: PgMemCtx<'static>,
    values: Vec<usize>,
    nulls: Vec<bool>,
}
impl RowShredder {
    pub(crate) fn new(layout: &TableLayout) -> Result<Self, SiftError> {
        let natts = layout.view().leaf.len() - 1;
        Ok(Self { cx: small_mcxt(c"sift_table row")?, values: vec![0; natts.max(1)], nulls: vec![false; natts.max(1)] })
    }
    /// Shows the row `tid` to `each`. What it points to is gone when this returns.
    pub(super) fn with_row(
        &mut self,
        layout: &TableLayout,
        desc: &PgTupleDesc,
        tid: CItemPointerData,
        source: RowSource<'_>,
        each: impl FnOnce(&mut super::datum_io::ShreddedRow<'_>) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let shown = self.show(layout, desc, tid, source, each);
        self.cx.reset()?;
        shown
    }
    fn show(
        &mut self,
        layout: &TableLayout,
        desc: &PgTupleDesc,
        tid: CItemPointerData,
        source: RowSource<'_>,
        each: impl FnOnce(&mut super::datum_io::ShreddedRow<'_>) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        // SAFETY: the context lives as long as its parent, which outlives this value.
        let _cx = unsafe { PgMcxtGuard::switch(self.cx.mcxt().as_ptr()) };
        let stored = match source {
            RowSource::Stored { pages, rec, generation, key } => Some(rec_tuple(pages, &rec, generation, key)?),
            _ => None,
        };
        let tuple = match source {
            RowSource::Tuple(tuple) => Some(tuple),
            _ => stored.as_ref().map(|t| t.as_ref()),
        };
        if let Some(tuple) = tuple {
            let natts = crate::table::f2::leaf_fast::natts(desc);
            if natts > self.values.len() || natts + 1 != layout.view().leaf.len() {
                return Err(SiftError::invariant("tuple descriptor does not match the writer layout"));
            }
            let (values, nulls) = (self.values.as_mut_ptr().cast(), self.nulls.as_mut_ptr().cast());
            unsafe {
                crate::table::f2::tuple::deform_heap(
                    tuple.as_ptr().cast(),
                    ptr::from_ref(desc).cast_mut(),
                    values,
                    nulls,
                )
            }?;
        }
        let row = match source {
            RowSource::Values(row) => row,
            _ => RowDatums { values: &self.values, nulls: &self.nulls },
        };
        row_in_rs(layout.view(), desc, tid, row, each)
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
#[derive(Debug)]
struct SegmentWriter {
    target: NonNull<HostWriteTarget>,
    writer: NonNull<ColSegWriter>,
}
impl SegmentWriter {
    fn writer(&mut self) -> &mut ColSegWriter {
        // SAFETY: this writer has a single owner until finish consumes it.
        unsafe { self.writer.as_mut() }
    }
}
#[derive(Debug)]
enum WriterLayout<'a> {
    Borrowed(&'a TableLayout),
    // Allocated in the sealer context, independent of the relation cache.
    Load(NonNull<TableLayout>),
}
impl WriterLayout<'_> {
    fn get(&self) -> &TableLayout {
        match self {
            Self::Borrowed(layout) => layout,
            // SAFETY: the load context owns this layout until the sealer is dropped.
            Self::Load(layout) => unsafe { layout.as_ref() },
        }
    }
}
pub(super) fn descriptor(rel: &HostRel) -> &PgTupleDesc {
    // SAFETY: the relation keeps its tuple descriptor live.
    crate::table::f2::leaf_fast::relation_desc(rel)
}
/// Gathers rows in an owned context and writes them into segments.
#[derive(Debug)]
pub(crate) struct Sealer<'a> {
    layout: WriterLayout<'a>,
    policy: Vec<SiftCcPolicyC>,
    rows: RowShredder,
    batch: NonNull<SiftColBatchC>,
    pending: bool,
    open: Option<SegmentWriter>,
    spec: SealSpec,
    cx: PgMemCtx<'static>,
}
impl Sealer<'static> {
    /// A load can span several opens of the same table.
    pub(super) fn for_load(rel: &HostRel, spec: SealSpec) -> Result<Self, SiftError> {
        // SAFETY: the load registry is drained before the transaction context is released.
        let _top = unsafe { PgMcxtGuard::switch(sift_pg_sys::pg::TopTransactionContext.cast()) };
        let cx = default_mcxt()?;
        drop(_top);
        let paths = super::seg_layout::declared_paths_rs(rel, 0, None)?;
        let layout = super::seg_layout::layout_build_rs(rel, cx.mcxt(), paths.as_deref())?;
        let layout = WriterLayout::Load(NonNull::from_ref(layout));
        Self::build(rel, layout, cx, spec)
    }
}
impl<'a> Sealer<'a> {
    pub(crate) fn new(rel: &HostRel, st: &'a F1TblRel, spec: SealSpec) -> Result<Self, SiftError> {
        Self::build(rel, WriterLayout::Borrowed(layout_of_rs(rel, st)?), default_mcxt()?, spec)
    }
    fn build(
        rel: &HostRel,
        layout: WriterLayout<'a>,
        cx: PgMemCtx<'static>,
        spec: SealSpec,
    ) -> Result<Self, SiftError> {
        // SAFETY: the sealer keeps the context alive until all its fields are dropped.
        let _cx = unsafe { PgMcxtGuard::switch(cx.mcxt().as_ptr()) };
        let view = layout.get().view();
        let rows = RowShredder::new(layout.get())?;
        let policy = layout_policy_rs(rel, &view)?;
        let raw = host::batch_create(cx.mcxt().as_ptr(), ptr::from_ref(view.schema.raw()).cast_mut().cast())?;
        let batch = NonNull::new(raw.cast()).ok_or_else(|| SiftError::invariant("missing writer batch"))?;
        Ok(Self { layout, policy, rows, batch, pending: false, open: None, spec, cx })
    }
    pub(crate) fn layout(&self) -> &TableLayout {
        self.layout.get()
    }
    fn batch(&mut self) -> &mut SiftColBatchC {
        // SAFETY: the batch belongs to this sealer and lives in its context.
        unsafe { self.batch.as_mut() }
    }
    /// Makes the memory of the writer current until the guard goes.
    pub(crate) fn enter(&self) -> impl Drop + '_ {
        // SAFETY: the context goes with this value or its parent, after every guard of a caller.
        unsafe { PgMcxtGuard::switch(self.cx.mcxt().as_ptr()) }
    }
    pub(crate) const fn is_open(&self) -> bool {
        self.open.is_some()
    }
    /// The open segment holds as many rows as it should.
    pub(crate) fn is_full(&self) -> bool {
        // SAFETY: the writer is open and nobody else uses it.
        self.open.as_ref().is_some_and(|open| unsafe { sift_colw_full(&mut *open.writer.as_ptr()) })
    }
    pub(crate) fn begin_superblock(&mut self, rel: &HostRel, sb: u32) -> Result<(), SiftError> {
        self.flush(rel)?;
        cbatch_reset(self.batch(), u64::from(sb))
    }
    /// Adds the row `tid` to the superblock.
    pub(crate) fn add(
        &mut self,
        rel: &HostRel,
        tid: CItemPointerData,
        source: RowSource<'_>,
        version: Option<RowVersion>,
    ) -> Result<(), SiftError> {
        let layout = self.layout.get();
        // SAFETY: the batch is disjoint from the row scratch space.
        let batch = unsafe { self.batch.as_mut() };
        self.pending = true;
        self.rows.with_row(layout, descriptor(rel), tid, source, |row| push(batch, &mut row.as_c(), version))
    }
    pub(crate) fn add_row(&mut self, row: &mut SiftColRowC) -> Result<(), SiftError> {
        self.pending = true;
        push(self.batch(), row, None)
    }
    /// Writes the rows of the superblock.
    pub(crate) fn flush(&mut self, rel: &HostRel) -> Result<(), SiftError> {
        if !core::mem::take(&mut self.pending) {
            return Ok(());
        }
        // SAFETY: only the writer changes during the switch, the context remains owned by self.
        let _cx = unsafe { PgMcxtGuard::switch(self.cx.mcxt().as_ptr()) };
        if self.open.is_none() {
            self.open = Some(self.open_segment(rel)?);
        }
        let open = self.open.as_mut().ok_or_else(|| SiftError::invariant("missing writer"))?;
        // SAFETY: the batch and writer are distinct allocations in this context.
        colw_add(open.writer(), unsafe { self.batch.as_ref() })
    }
    fn open_segment(&self, rel: &HostRel) -> Result<SegmentWriter, SiftError> {
        let schema = self.layout().view().schema.raw();
        // SAFETY: the caller holds this relation open.
        let generation = unsafe { sift_store_new_gen(rel.as_ptr()) };
        let target =
            NonNull::new(host::write_begin(rel.as_ptr(), 1)?).ok_or_else(|| SiftError::invariant("missing target"))?;
        unsafe { host::write_expect(target.as_ptr().cast(), self.spec.expect) }?;
        let format = i64::from(tbl_col_format_rs(self.spec.vers));
        let budget = self.spec.budget;
        // SAFETY: the open target, policy and context outlive the writer.
        let writer =
            colw_begin(format, unsafe { target.as_ref() }, schema, &self.policy, self.cx.mcxt(), generation, budget)?;
        let writer = NonNull::new(writer).ok_or_else(|| SiftError::invariant("missing segment writer"))?;
        let mut open = SegmentWriter { target, writer };
        let mut spec = SiftCPaggSpecC::new_zeroed();
        pagg_spec(rel, self.layout().view().schema, &mut spec)?;
        sift_rs_colw_set_preagg(open.writer(), &spec)?;
        Ok(open)
    }
    /// Writes what is pending and completes the open segment, when there is one.
    pub(crate) fn finish(&mut self, rel: &HostRel) -> Result<Option<CSiftSegEntry>, SiftError> {
        self.flush(rel)?;
        let Some(mut open) = self.open.take() else {
            return Ok(None);
        };
        let _cx = self.enter();
        let mut seg = CSiftSegEntry::default();
        colw_finish(open.writer(), &mut seg)?;
        host::write_finish(open.target.as_ptr())?;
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
