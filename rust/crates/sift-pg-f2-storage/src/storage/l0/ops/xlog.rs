use crate::f2::storage::granule::part::write_abi::sift_r3_gpw_xid_to_fxid;
use crate::f2::storage::l0::ops::{
    CXlL0Append, sift_r3_l0_xlog_append_try, sift_r3_l0_xlog_desc_try, sift_r3_l0_xlog_redo_try,
};
use core::ffi::{c_char, c_int, c_void};
#[derive(Debug)]
pub struct SiftR3L0XlogAppendArgs {
    pub rel: *mut sift_abi::HostRel,
    pub buf: c_int,
    pub part_gen: u64,
    pub part_id: u32,
    pub prev_blk: u32,
    pub chain_pages: u16,
    pub chain_rows: u32,
    pub page_flags: u16,
    pub is_new: bool,
    pub seal: bool,
    pub batch: *const c_char,
}
pub unsafe fn sift_r3_l0_xlog_append(
    SiftR3L0XlogAppendArgs {
        rel,
        buf,
        part_gen,
        part_id,
        prev_blk,
        chain_pages,
        chain_rows,
        page_flags,
        is_new,
        seal,
        batch,
    }: SiftR3L0XlogAppendArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (bytes, xmin) = (
            *batch.byte_add(4).cast::<u32>(),
            *batch.byte_add(8).cast::<u32>(),
        );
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
        sift_r3_l0_xlog_append_try(rel, buf, &rec, batch)?;
        Ok(())
    }
}
pub unsafe fn sift_r3_l0_xlog_redo(r: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_l0_xlog_redo_try(r) }?;
    Ok(())
}
pub unsafe fn sift_r3_l0_xlog_desc(
    buf: *mut c_void,
    r: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_l0_xlog_desc_try(buf, r) }?;
    Ok(())
}
