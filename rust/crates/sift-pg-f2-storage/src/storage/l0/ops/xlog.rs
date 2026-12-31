use crate::f2::storage::build::bl::{page_mut, slab_append};
use crate::f2::storage::build::du::buf_page_and_blk;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::granule::part::write_abi::sift_r3_gpw_xid_to_fxid;
use crate::f2::storage::l0::ops::{CXlL0Append, SIFT_L0_COMPACT_HDR, sift_r3_l0_xlog_append_try};
use core::ffi::{c_char, c_int};
use sift_host::SiftError;
use sift_pg_base::pg::wal::{RedoRead, WalRecord, describe};
use sift_pg_base::wal_record;

pub unsafe fn sift_r3_l0_xlog_append(
    rel: *mut sift_abi::HostRel,
    buf: c_int,
    part_gen: u64,
    part_id: u32,
    prev_blk: u32,
    chain_pages: u16,
    chain_rows: u32,
    page_flags: u16,
    is_new: bool,
    seal: bool,
    batch: *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let bh = sift_pg_base::guard::opt_slice(batch.cast::<u8>(), 12);
        let (bytes, xmin) =
            (u32::from_le_bytes([bh[4], bh[5], bh[6], bh[7]]), u32::from_le_bytes([bh[8], bh[9], bh[10], bh[11]]));
        let rec = CXlL0Append {
            part_gen,
            fxid: sift_r3_gpw_xid_to_fxid(xmin),
            prev_blk,
            part_id,
            chain_rows,
            chain_pages,
            page_flags,
            batch_bytes: bytes as u16,
            is_new: u8::from(is_new),
            seal: u8::from(seal),
            pad: 0,
        };
        let bytes = sift_pg_base::guard::opt_slice(batch.cast::<u8>(), usize::from(rec.batch_bytes));
        slab_append(&rec, bytes).ready(page_mut(buf_page_and_blk(buf).0.cast()))?;
        sift_r3_l0_xlog_append_try(rel, buf, &rec, batch)
    }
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
    slab_append(&rec, batch).ready(&mut page)?.apply();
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
