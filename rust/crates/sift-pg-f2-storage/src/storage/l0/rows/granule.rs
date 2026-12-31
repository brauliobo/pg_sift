//! The batches of a slab that hold a granule, as a source of rows.

use sift_pg_base::pg::McxtOps;
use core::marker::PhantomData;
use core::ops::Range;
use std::rc::Rc;

use sift_f2_l0::batch_wire::BatchHeader;
use sift_f2_l0::rows::batch::Pick;
use sift_f2_l0::rows::{Cell, ColumnSource, GranuleReader, Kind, Layout, RowHead, Value};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::zero::FromZeros;

use crate::f2::storage::abi::base::sift_f2d_mcxt_create;
use crate::f2::storage::abi::consts::SIFT_L0_BATCH_HDR_SIZE;
use crate::f2::storage::abi::granule::{CGranuleHeader, CGranuleView, CStrCell};
use crate::f2::storage::granule::core::{
    exc_payload_one, sift_rs_granule_chunk_len, sift_rs_granule_f8, sift_rs_granule_ints, sift_rs_granule_open,
    sift_rs_granule_strs_range, sift_rs_granule_tags, sift_rs_granule_tids_head,
};
use crate::pg::externs::TopMemoryContext;

/// A granule inside a batch.
struct BatchGranule<'a> {
    view: CGranuleView,
    batch: PhantomData<&'a [u8]>,
}

impl<'a> BatchGranule<'a> {
    fn open(batch: &'a [u8], header: &BatchHeader) -> Result<Self, SiftError> {
        let granule = &batch[SIFT_L0_BATCH_HDR_SIZE..header.bytes as usize];
        if !granule.as_ptr().cast::<CGranuleHeader>().is_aligned() {
            return Err(SiftError::corrupt_index("sift: a slab batch does not begin at a multiple of 8 bytes"));
        }
        let mut view = CGranuleView::new_zeroed();
        // SAFETY: the record is aligned, and the length is that of `granule`, which the view borrows.
        let nrows = unsafe {
            sift_rs_granule_open(granule.as_ptr().cast(), granule.len() as u32, core::ptr::null(), &mut view)?;
            (*view.hdr).nrows
        };
        if nrows != header.nrows {
            let of = header.nrows;
            let msg = format!("sift: a slab batch of {of} rows holds a granule of {nrows}");
            return Err(SiftError::corrupt_data(msg));
        }
        Ok(Self { view, batch: PhantomData })
    }

    fn tids(&self, header: &BatchHeader) -> Result<Vec<u64>, SiftError> {
        let mut tids = vec![0; header.nrows.into()];
        // SAFETY: `open` checked that the granule has as many rows as `tids`.
        unsafe { sift_rs_granule_tids_head(&self.view, header.nrows.into(), tids.as_mut_ptr())? };
        Ok(tids)
    }
}

enum ChunkValues {
    Int(Vec<i64>),
    Float(Vec<f64>),
    /// Those of the rows asked for alone.
    Text(Vec<CStrCell>),
}

impl ChunkValues {
    fn room(kind: Kind, len: usize, texts: usize) -> Self {
        match kind {
            Kind::Int => Self::Int(vec![0; len]),
            Kind::Float => Self::Float(vec![0.0; len]),
            Kind::Text => Self::Text(vec![CStrCell { p: core::ptr::null(), len: 0, isnull: true }; texts]),
        }
    }
}

/// The values of one column of a granule. Texts lie in the granule or in the memory context that was current.
struct ColumnChunk<'a> {
    view: &'a CGranuleView,
    col: i32,
    first: usize,
    nulls: Vec<bool>,
    tags: Vec<u8>,
    values: ChunkValues,
}

impl<'a> ColumnChunk<'a> {
    fn read(granule: &'a BatchGranule<'_>, col: usize, kind: Kind, span: &Range<usize>) -> Result<Self, SiftError> {
        let (view, col, mut len, mut ntags) = (&granule.view, col as i32, 0, 0);
        // SAFETY: each array has a place for each of the `len` values in the chunk, and that of texts one for each of
        // `span`.
        unsafe {
            sift_rs_granule_chunk_len(view, col, &mut len)?;
            let len = len.max(1) as usize;
            let values = ChunkValues::room(kind, len, span.len());
            let mut chunk = Self { view, col, first: span.start, nulls: vec![false; len], tags: vec![0; len], values };
            let nulls = chunk.nulls.as_mut_ptr();
            match &mut chunk.values {
                ChunkValues::Int(to) => sift_rs_granule_ints(view, col, to.as_mut_ptr(), nulls),
                ChunkValues::Float(to) => sift_rs_granule_f8(view, col, to.as_mut_ptr(), nulls),
                ChunkValues::Text(to) => {
                    let (from, end) = (span.start as i32, span.end as i32);
                    sift_rs_granule_strs_range(view, col, from, end, false, to.as_mut_ptr())
                }
            }?;
            sift_rs_granule_tags(view, col, chunk.tags.as_mut_ptr(), &mut ntags)?;
            Ok(chunk)
        }
    }

    #[inline]
    fn cell(&self, row: usize) -> Result<Cell<'_>, SiftError> {
        let value = match &self.values {
            ChunkValues::Int(values) => (!self.nulls[row]).then(|| Value::Int(values[row])),
            ChunkValues::Float(values) => (!self.nulls[row]).then(|| Value::Float(values[row])),
            ChunkValues::Text(texts) => {
                let text = &texts[row - self.first];
                // SAFETY: the text stays in the granule or in the context of this chunk.
                (!text.isnull).then(|| Value::Text(unsafe { opt_slice(text.p.cast(), text.len as usize) }))
            }
        };
        let tag = self.tags[row];
        if tag == 0 {
            return Ok(Cell { value, tag, payload: &[] });
        }
        let (at, len) = exc_payload_one(self.view, self.col, row as i32)?;
        // SAFETY: as for the text.
        Ok(Cell { value, tag, payload: unsafe { opt_slice(at.cast(), len as usize) } })
    }

    /// The places of the elements of the rows in `span`, when this column counts them.
    fn elems(&self, span: &Range<usize>) -> Range<usize> {
        let ChunkValues::Int(values) = &self.values else { return 0..0 };
        let count =
            |rows: Range<usize>| rows.filter(|&row| !self.nulls[row]).map(|row| values[row] as u32 as usize).sum();
        let first: usize = count(0..span.start);
        first..first + count(span.clone())
    }
}

struct GranuleColumns<'a> {
    granule: BatchGranule<'a>,
    cols: Option<&'a [bool]>,
    layout: Rc<Layout>,
    span: Range<usize>,
    /// Per group column, the places of the elements of the rows in `span`.
    elems: Vec<Range<usize>>,
    column_cx: &'a mut PgMemCtx<'static>,
}

impl ColumnSource for GranuleColumns<'_> {
    fn values(
        &mut self,
        col: usize,
        count: usize,
        put: &mut impl FnMut(&Cell<'_>) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        if self.cols.is_some_and(|cols| !cols[col]) {
            return (0..count).try_for_each(|_| put(&Cell::NULL));
        }
        let parent = self.layout.parent(col);
        let span = parent.map_or(&self.span, |group| &self.elems[group]).clone();
        if span.is_empty() {
            return Ok(());
        }
        self.elems[col] = self.column_cx.mcxt().switch(|| {
            let chunk = ColumnChunk::read(&self.granule, col, self.layout.kinds()[col], &span)?;
            span.clone().try_for_each(|row| put(&chunk.cell(row)?))?;
            Ok::<_, SiftError>(if parent.is_none() { chunk.elems(&span) } else { 0..0 })
        })?;
        self.column_cx.reset()
    }
}

/// Reads the batches of a slab that hold a granule, with one memory context for the values of a column at a time.
#[derive(Debug)]
pub struct SlabGranules {
    layout: Rc<Layout>,
    column_cx: Option<PgMemCtx<'static>>,
}

impl SlabGranules {
    pub fn new(layout: &Rc<Layout>) -> Self {
        Self { layout: Rc::clone(layout), column_cx: None }
    }
}

fn column_context() -> Result<PgMemCtx<'static>, SiftError> {
    // SAFETY: the new context belongs to the returned value alone, and its parent is never deleted.
    unsafe {
        let cx = sift_f2d_mcxt_create(TopMemoryContext, c"sift granule column".as_ptr())?;
        PgMemCtx::from_owned(cx).ok_or_else(|| SiftError::invariant("a memory context without an address"))
    }
}

impl GranuleReader for SlabGranules {
    fn rows<'a>(
        &'a mut self,
        batch: &'a [u8],
        pick: &'a Pick<'_>,
    ) -> Result<(Vec<RowHead>, impl ColumnSource), SiftError> {
        let header = BatchHeader::read(batch)?;
        let granule = BatchGranule::open(batch, &header)?;
        let tids = granule.tids(&header)?;
        let span = match pick.tid {
            None => 0..tids.len(),
            Some(tid) => tids.iter().position(|&at| at == tid).map_or(0..0, |row| row..row + 1),
        };
        let head = |&tid: &u64| RowHead { tid, xmin: header.xmin, cmin: header.cmin, subxid: 0 };
        let heads = tids[span.clone()].iter().map(head).collect();
        let (cols, layout) = (pick.cols, Rc::clone(&self.layout));
        let column_cx = match &mut self.column_cx {
            Some(made) => made,
            none => none.insert(column_context()?),
        };
        let elems = vec![0..0; layout.ncols()];
        Ok((heads, GranuleColumns { granule, cols, layout, span, elems, column_cx }))
    }

    fn tids(&mut self, batch: &[u8]) -> Result<Vec<u64>, SiftError> {
        let header = BatchHeader::read(batch)?;
        BatchGranule::open(batch, &header)?.tids(&header)
    }
}
