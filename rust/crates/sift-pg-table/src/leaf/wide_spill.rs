//! Wide values of new rows, moved to pages of their own; the row keeps a reference to them.

use core::ptr;

use sift_abi::HostRel;
use sift_abi::ffi::CSiftExtent;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_PAGE_PAYLOAD};
use sift_alloc::{BudgetVec, Full};
use sift_f2_l0::rows::Rows;
use sift_host::SiftError;
use sift_pg_base::abi::consts::MAX_ALLOC_SIZE;
use sift_pg_base::abi::consts_shared::SIFT_PT_DATA;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::guard;
use sift_pg_col::compress::{sift_colz_available, sift_colz_bound, sift_colz_compress};
use sift_table_am::ddl_vac_engine::slice_blob_extents;
use sift_table_f2::blob::SiftTblBlobRefHdr;
use sift_table_f2::leaf_page_smp_records::SIFT_COLTAG_WIDE_RAW;

use crate::common::{
    SIFT_BLOB_FLAG_INLINE, SIFT_BLOB_FLAG_LZ4, SIFT_PAGE_HDR_SIZE, SIFT_TBL_BLOB_MAGIC, SIFT_TBL_WIDE_THRESHOLD,
    sift_crc32c,
};
use crate::host::{
    new_gen_inner, sift_bulk_abort, sift_bulk_begin, sift_bulk_end, sift_bulk_extend, sift_bulk_page,
    sift_bulk_run_abort, sift_bulk_run_begin, sift_bulk_run_end, sift_bulk_run_fresh, sift_bulk_run_page,
    sift_bulk_run_write, sift_fsm_alloc_stream, sift_fsm_release_quiet, sift_page_init_part,
};
use crate::leaf::sift_f2_pg_point;
use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;

struct WideValue {
    col: usize,
    row: usize,
    page_gen: u64,
    compressed: Option<BudgetVec<u8>>,
    extents: Vec<(u32, u32)>,
}

impl WideValue {
    fn raw<'a>(&self, rows: &'a Rows) -> &'a [u8] {
        rows.cell(self.col, self.row).payload
    }

    fn stored<'a>(&'a self, rows: &'a Rows) -> &'a [u8] {
        self.compressed.as_deref().unwrap_or_else(|| self.raw(rows))
    }

    fn pages(&self, rows: &Rows) -> u64 {
        let len = self.stored(rows).len();
        if len > SIFT_TBL_WIDE_THRESHOLD as usize { len.div_ceil(SIFT_PAGE_PAYLOAD) as u64 } else { 0 }
    }

    /// What the row keeps: where the value lies or, when it is short, the value itself.
    fn reference(&self, rows: &Rows) -> Vec<u8> {
        let (stored, inline) = (self.stored(rows), self.extents.is_empty());
        let compressed = if self.compressed.is_some() { SIFT_BLOB_FLAG_LZ4 } else { 0 };
        SiftTblBlobRefHdr {
            magic: SIFT_TBL_BLOB_MAGIC,
            raw_len: self.raw(rows).len() as u32,
            stored_len: stored.len() as u32,
            // SAFETY: the bytes are those of `stored`.
            crc32c: unsafe { sift_crc32c(stored.as_ptr().cast(), stored.len()) },
            flags: compressed | if inline { SIFT_BLOB_FLAG_INLINE } else { 0 },
            nextents: self.extents.len() as u16,
            pad: 0,
            generation: self.page_gen,
        }
        .encode(&self.extents, if inline { stored } else { &[] })
    }
}

/// `raw` compressed, if that saves an eighth.
fn compress(raw: &[u8], scratch: &mut BudgetVec<u8>) -> Result<Option<BudgetVec<u8>>, Full> {
    let alg = i32::from(SIFT_CC_ALG_LZ4);
    let bound = if sift_colz_available(alg) { sift_colz_bound(alg, raw.len()) } else { 0 };
    if bound == 0 || bound > MAX_ALLOC_SIZE {
        return Ok(None);
    }
    scratch.resize(bound, 0)?;
    // SAFETY: `scratch` has room for `bound` bytes.
    let len = unsafe { sift_colz_compress(alg, 0, raw.as_ptr(), raw.len(), scratch.as_mut_ptr(), bound) };
    let pays = len > 0 && len < raw.len() / 8 * 7;
    pays.then(|| scratch.beside(len, scratch[..len].iter().copied())).transpose()
}

struct Pages {
    rel: *mut HostRel,
    writer: [u64; 32],
    run: *mut core::ffi::c_void,
}

impl Pages {
    fn put(&mut self, block: u32, page_gen: u64, part: &[u8]) -> Result<(), SiftError> {
        // SAFETY: the writer and the run are open, and a page they give has room for the header and `part`.
        unsafe {
            let fresh = !self.run.is_null() && sift_bulk_run_fresh(self.run.cast(), block);
            let page = if fresh {
                sift_bulk_run_page(self.run.cast())?
            } else {
                sift_bulk_page(self.writer.as_mut_ptr().cast(), block)?
            };
            sift_page_init_part(page, SIFT_PT_DATA as u32, page_gen, 0);
            opt_slice_mut(page.add(SIFT_PAGE_HDR_SIZE).cast(), part.len()).copy_from_slice(part);
            page.byte_add(sift_pg_base::sys::pg_layout().page_lower)
                .cast::<u16>()
                .write_unaligned((SIFT_PAGE_HDR_SIZE + part.len()) as u16);
            if fresh {
                sift_bulk_run_write(self.run.cast(), block, page)?;
            }
        }
        Ok(())
    }

    fn write(&mut self, rows: &Rows, values: &mut [WideValue], extents: &[CSiftExtent]) -> Result<(), SiftError> {
        let count = extents.len() as i32;
        // SAFETY: the extents are allocated, and `writer` was begun for `rel`.
        unsafe {
            self.run = sift_bulk_run_begin(self.rel, extents.as_ptr(), count)?;
            if self.run.is_null() {
                sift_bulk_extend(self.rel, extents.as_ptr(), count)?;
            }
        }
        let extents: Vec<(u32, u32)> = extents.iter().map(|extent| (extent.start, extent.nblocks)).collect();
        let (mut at, mut offset) = (0, 0);
        for value in values {
            let pages = value.pages(rows);
            if pages == 0 {
                continue;
            }
            value.extents = slice_blob_extents(&extents, &mut at, &mut offset, pages);
            let blocks = value.extents.iter().flat_map(|&(start, len)| start..start + len);
            for (block, part) in blocks.zip(value.stored(rows).chunks(SIFT_PAGE_PAYLOAD)) {
                self.put(block, value.page_gen, part)?;
            }
        }
        // SAFETY: as above.
        unsafe {
            sift_f2_pg_point(c"sift-table-blob-buffered".as_ptr());
            sift_bulk_end(self.writer.as_mut_ptr().cast())?;
            if self.run.is_null() { Ok(()) } else { sift_bulk_run_end(self.run.cast()) }
        }
    }
}

fn write_pages(rel: *mut HostRel, rows: &Rows, values: &mut [WideValue]) -> Result<(), SiftError> {
    let npages: u64 = values.iter().map(|value| value.pages(rows)).sum();
    if npages == 0 {
        return Ok(());
    }
    let mut extents = vec![CSiftExtent::default(); (npages / 1024) as usize + 32];
    // SAFETY: `extents` has room for as many as the call may return.
    let count = guard(|| unsafe { sift_fsm_alloc_stream(rel, npages, extents.as_mut_ptr(), extents.len() as i32) })?;
    extents.truncate(count.max(0) as usize);
    let mut pages = Pages { rel, writer: [0; 32], run: ptr::null_mut() };
    // SAFETY: `writer` is as large as a bulk writer.
    unsafe { sift_bulk_begin(pages.writer.as_mut_ptr().cast(), rel) };
    pages.write(rows, values, &extents).inspect_err(|_| {
        // SAFETY: the writer and the run, if there is one, are still open.
        unsafe {
            sift_bulk_abort(pages.writer.as_mut_ptr().cast(), 0);
            if !pages.run.is_null() {
                sift_bulk_run_abort(pages.run.cast());
            }
            sift_fsm_release_quiet(rel, extents.as_ptr(), count, 0);
        }
    })
}

/// Moves the wide values of new rows to pages of their own, and leaves references in their place.
///
/// # Safety
/// `rel` is an open relation of the table access method.
pub unsafe fn spill_wide_values(rel: *mut HostRel, rows: &mut Rows) -> Result<(), SiftError> {
    let is_wide = |tag: &u8| *tag == SIFT_COLTAG_WIDE_RAW;
    let count_in = |&col: &usize| rows.column(col).tags().iter().filter(|tag| is_wide(tag)).count();
    let count: usize = rows.layout().top().iter().map(count_in).sum();
    if count == 0 {
        return Ok(());
    }
    let first_gen = new_gen_inner(rel, count as u32)?;
    let _charge = rows.budget().charge(count * size_of::<WideValue>())?;
    let (mut values, mut scratch) = (Vec::with_capacity(count), BudgetVec::new(rows.budget())?);
    for &col in rows.layout().top() {
        for (row, _) in rows.column(col).tags().iter().enumerate().filter(|(_, tag)| is_wide(tag)) {
            let compressed = compress(rows.cell(col, row).payload, &mut scratch)?;
            let page_gen = first_gen + values.len() as u64;
            values.push(WideValue { col, row, page_gen, compressed, extents: Vec::new() });
        }
    }
    drop(scratch);
    write_pages(rel, rows, &mut values)?;
    for value in values {
        let reference = value.reference(rows);
        rows.set_payload(value.col, value.row, SIFT_COLTAG_WIDE_BLOB, &reference)?;
    }
    Ok(())
}
