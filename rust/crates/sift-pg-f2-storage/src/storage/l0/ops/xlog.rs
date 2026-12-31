use crate::f2::manifest::edit::PgBuf;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::ops::pg::l0::log_append;
use crate::f2::storage::l0::ops::{CXlL0Append, SIFT_L0_COMPACT_HDR};
use sift_abi::HostRel;
use sift_f2_l0::slab_page::{NewSlab, SlabAppend};
use sift_host::SiftError;
use sift_pg_base::pg::wal::{RedoRead, WalRecord, describe};
use sift_pg_base::wal_record;

impl CXlL0Append {
    fn of(append: &SlabAppend<'_>) -> Self {
        let mut rec = Self {
            fxid: append.fxid,
            prev_blk: sift_abi::pg::INVALID_BLOCK_NUMBER,
            chain_rows: append.chain_rows,
            batch_bytes: append.batch.len() as u16,
            seal: u8::from(append.seal),
            ..Self::default()
        };
        if let Some(new) = append.new_page {
            (rec.part_gen, rec.part_id, rec.is_new) = (new.generation, new.part_id, 1);
            (rec.prev_blk, rec.chain_pages, rec.page_flags) = (new.prev_blk, new.chain_pages, new.flags);
        }
        rec
    }

    /// `batch` holds as many bytes as the record says.
    pub(crate) fn append<'b>(&self, batch: &'b [u8]) -> SlabAppend<'b> {
        let new_page = (self.is_new != 0).then_some(NewSlab {
            generation: self.part_gen,
            part_id: self.part_id,
            prev_blk: self.prev_blk,
            chain_pages: self.chain_pages,
            flags: self.page_flags,
        });
        SlabAppend { new_page, batch, fxid: self.fxid, chain_rows: self.chain_rows, seal: self.seal != 0 }
    }
}

/// Puts a batch on the page of a slab, in a record of the kind that [`l0_redo`] replays.
pub(crate) fn log_slab_append(rel: &HostRel, page: &mut PgBuf, append: SlabAppend<'_>) -> Result<(), SiftError> {
    append.ready(page.page_mut()?)?;
    // SAFETY: the page is locked exclusively, and the batch was checked against it.
    unsafe { log_append(rel, page.raw(), &CXlL0Append::of(&append), append.batch) }
}
/// `data` holds at least the record.
fn parse(data: &[u8]) -> CXlL0Append {
    wal_record!(
        data,
        CXlL0Append {
            part_gen,
            fxid,
            prev_blk,
            part_id,
            chain_rows,
            chain_pages,
            page_flags,
            batch_bytes,
            is_new,
            seal,
            pad
        }
    )
}
pub fn l0_redo(record: WalRecord<'_>) -> Result<(), SiftError> {
    let data = record.data();
    let len = data.len();
    if len < size_of::<CXlL0Append>() {
        return Err(corrupt_err(format!("sift L0 append record of {len} bytes")));
    }
    let (rec, old_batch) = (parse(data), &data[size_of::<CXlL0Append>()..]);
    let bytes = usize::from(rec.batch_bytes);
    let legacy = !old_batch.is_empty();
    if bytes < SIFT_L0_COMPACT_HDR || (legacy && old_batch.len() != bytes) {
        return Err(corrupt_err(format!("sift L0 append record length {len} mismatches batch {bytes}")));
    }
    if !legacy && !record.has_block(0) {
        return Err(corrupt_err("sift L0 append record missing block reference"));
    }
    let mut block = record.redo(0, if rec.is_new != 0 { RedoRead::New } else { RedoRead::Content })?;
    let Some(mut page) = block.page() else { return Ok(()) };
    let batch = if legacy { old_batch } else { record.block_data(0).unwrap_or_default() };
    if batch.len() != bytes {
        let held = batch.len();
        return Err(corrupt_err(format!("sift L0 append block data length {held} mismatches batch {bytes}")));
    }
    rec.append(batch).ready(&mut page)?.apply();
    page.finish();
    Ok(())
}
pub fn l0_describe(data: &[u8]) -> String {
    describe::<CXlL0Append>(data, |data| {
        let rec = parse(data);
        let (part, new, seal, bytes) = (rec.part_id, rec.is_new, rec.seal, rec.batch_bytes);
        format!("part {part} new {new} seal {seal} bytes {bytes} chain_rows {}", rec.chain_rows)
    })
}
