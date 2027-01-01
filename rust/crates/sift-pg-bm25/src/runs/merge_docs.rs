use super::io::{attr_cols, io_put_attrs_rs, io_varint_rs};
use super::reader::reader_next_doc_rs;
use super::*;
use crate::host::check_interrupts_err;
use core::cmp::Ordering;
use sift_bm25::segment::batch::{AttributeBatch, DocBatch};
use sift_host::SiftError;
use std::collections::BinaryHeap;
struct MergedDocs {
    keys: [u64; BATCH],
    lengths: [u16; BATCH],
    fields: [u16; BATCH * SIFT_MAX_FIELDS],
    values: Vec<i64>,
    nulls: [u8; BATCH],
    layout: u16,
    nf: usize,
}
impl MergedDocs {
    fn emit(&self, mo: &mut MergeOutput<'_, '_>, n: usize) -> Result<(), SiftError> {
        let cols = attr_cols(self.layout);
        let docs = DocBatch {
            keys: &self.keys[..n],
            lengths: &self.lengths[..n],
            field_lengths: &self.fields[..n * self.nf],
            attributes: (self.layout != 0)
                .then_some(AttributeBatch { values: &self.values[..n * cols], nulls: &self.nulls[..n] }),
        };
        let (io, prev) = match mo {
            MergeOutput::Segment(writer) => {
                return unsafe { crate::writer::add_docs(writer, docs) };
            }
            MergeOutput::Run { io, prev, .. } => (io, prev),
        };
        for (i, &key) in docs.keys.iter().enumerate() {
            io_varint_rs(io, key.wrapping_sub(*prev))?;
            io_varint_rs(io, u64::from(docs.lengths[i]))?;
            for &length in &docs.field_lengths[i * self.nf..(i + 1) * self.nf] {
                io_varint_rs(io, u64::from(length))?;
            }
            if let Some(attrs) = docs.attributes {
                io_put_attrs_rs(io, self.layout, &attrs.values[i * cols..(i + 1) * cols], attrs.nulls[i])?;
            }
            *prev = key;
        }
        Ok(())
    }
}
fn report_merge_docs_rs(mo: &MergeOutput<'_, '_>, done: u64) -> Result<(), SiftError> {
    if let MergeOutput::Run { home, .. } = mo {
        if let Some(cb) = home.progress
            && home.merge_total > 0
        {
            let mut at = home.merge_done.saturating_add(done);
            if at >= home.merge_total {
                at = home.merge_total - 1;
            }
            unsafe {
                runs_report_progress(cb, at, home.merge_total)?;
            }
        }
    }
    Ok(())
}
#[derive(Copy, Clone, Eq, PartialEq)]
struct DocHeapItem {
    key: u64,
    rd: usize,
}
impl Ord for DocHeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other.key.cmp(&self.key)
    }
}
impl PartialOrd for DocHeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
pub(crate) fn runs_merge_docs_rs(
    mo: &mut MergeOutput<'_, '_>,
    readers: &mut [CRunReader<'_>],
) -> Result<(), SiftError> {
    let Some(first) = readers.first() else {
        return Ok(());
    };
    let (layout, nf) = (first.attr_layout, first.nf.max(0) as usize);
    let nr = readers.len();
    let na = attr_cols(layout);
    let mut docs = MergedDocs {
        keys: [0; BATCH],
        lengths: [0; BATCH],
        fields: [0; BATCH * SIFT_MAX_FIELDS],
        values: vec![0; BATCH * na],
        nulls: [0; BATCH],
        layout,
        nf,
    };
    let mut order: Vec<usize> = (0..nr).collect();
    sift_host::sort::sort_by_key(&mut order, |&i| readers[i].klo);
    let mut heap: BinaryHeap<DocHeapItem> = BinaryHeap::with_capacity(nr);
    let (mut next, mut n, mut done) = (0usize, 0usize, 0u64);
    loop {
        while let Some(&next_rd) = order.get(next) {
            if let Some(tk) = heap.peek().map(|h| h.key)
                && readers[next_rd].klo > tk
            {
                break;
            }
            next += 1;
            if reader_next_doc_rs(&mut readers[next_rd])? {
                heap.push(DocHeapItem { key: readers[next_rd].dkey, rd: next_rd });
            }
        }
        let Some(item) = heap.pop() else {
            break;
        };
        let top = &mut readers[item.rd];
        docs.keys[n] = top.dkey;
        if nf > 0 {
            docs.fields[n * nf..(n + 1) * nf].copy_from_slice(&top.dfdl[..nf]);
        }
        if na > 0 {
            docs.values[n * na..(n + 1) * na].copy_from_slice(&top.attrs[..na]);
            docs.nulls[n] = top.nulls;
        }
        docs.lengths[n] = top.ddl;
        n += 1;
        if reader_next_doc_rs(top)? {
            heap.push(DocHeapItem { key: top.dkey, rd: item.rd });
        }
        if n == BATCH {
            docs.emit(mo, n)?;
            done += n as u64;
            report_merge_docs_rs(mo, done)?;
            n = 0;
            check_interrupts_err()?;
        }
    }
    if n > 0 {
        docs.emit(mo, n)?;
        report_merge_docs_rs(mo, done + n as u64)?;
    }
    Ok(())
}
