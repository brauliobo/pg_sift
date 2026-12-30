use crate::f2::storage::build::bl::{page_mut, slab_append};
use crate::f2::storage::build::du::buf_page_and_blk;
use crate::f2::storage::granule::part::write_abi::sift_r3_gpw_xid_to_fxid;
use crate::f2::storage::l0::ops::{
    CXlL0Append, sift_r3_l0_xlog_append_try, sift_r3_l0_xlog_desc_try, sift_r3_l0_xlog_redo_try,
};
use core::ffi::{c_char, c_int, c_void};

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
pub unsafe fn sift_r3_l0_xlog_redo(r: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_l0_xlog_redo_try(r) }?;
    Ok(())
}
pub unsafe fn sift_r3_l0_xlog_desc(buf: *mut u8, r: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_l0_xlog_desc_try(buf, r) }?;
    Ok(())
}
