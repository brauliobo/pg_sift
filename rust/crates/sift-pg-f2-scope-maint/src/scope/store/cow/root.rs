pub use crate::f2::scope::store::common::CScopeChunkExtent;
use crate::scope::store::chunk::cow::CScopeCowSpan;
use core::ffi::c_void;
use core::mem::size_of;
use sift_abi::HostRel;
use sift_f2_wire::page::crc32c;
const _: () = assert!(size_of::<CScopeChunkExtent>() == 24);
use crate::scope::store::cow::ext_rt::sift_f2b_hook_cow_move_chunk_run;
pub(crate) use crate::scope::store::cow::ext_rt::sift_f2s_obj_limit;
pub(crate) unsafe fn sift_rs_f2b_cow_root_crc(
    owner_gen: u64,
    first_gen: u64,
    exts: *const CScopeChunkExtent,
    nextents: u32,
) -> u32 {
    let mut buf = Vec::with_capacity(16 + (nextents as usize) * size_of::<CScopeChunkExtent>());
    buf.extend_from_slice(&owner_gen.to_ne_bytes());
    buf.extend_from_slice(&first_gen.to_ne_bytes());
    if nextents > 0 && !exts.is_null() {
        let bytes = unsafe {
            sift_pg_base::guard::opt_slice(exts as *const u8, (nextents as usize) * size_of::<CScopeChunkExtent>())
        };
        buf.extend_from_slice(bytes);
    }
    crc32c(&buf)
}
pub(crate) unsafe fn sift_rs_f2b_cow_logical_to_phys(
    spans: &[CScopeCowSpan],
    span_borrowed: *const u64,
    nspans: u32,
    borrowed_total: u64,
    off: u64,
) -> u64 {
    unsafe {
        if borrowed_total == 0 || nspans == 0 {
            return off;
        }
        let sl = spans;
        let lo = sl.partition_point(|s| s.off + s.len <= off);
        let sub = if lo > 0 { *span_borrowed.add(lo - 1) } else { 0 };
        off - sub
    }
}
pub(crate) use crate::scope::store::cow::ext_rt::{
    sift_f2b_hook_cow_extent_open_run as sift_rs_f2b_scope_extent_open,
    sift_f2b_hook_cow_extent_read_run as sift_rs_f2b_scope_extent_read,
    sift_f2b_hook_cow_root_read_run as sift_rs_f2b_scope_root_read,
    sift_f2b_hook_cow_write_root_hdr_run as sift_rs_f2b_write_root_header,
};
pub(crate) unsafe fn sift_rs_f2b_move_chunk(
    rel: &HostRel,
    ord: i32,
    slot: u32,
    gen_id: u64,
    header: u32,
    cut: u32,
    to: *const c_void,
    nto: i32,
    root_to: *const c_void,
    nroot_to: i32,
    applied_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2b_hook_cow_move_chunk_run(
            rel,
            ord,
            slot,
            gen_id,
            header,
            cut,
            to,
            nto,
            root_to.cast(),
            nroot_to,
            applied_out,
        )
    }
}
pub(crate) use crate::scope::store::cow::ext_rt::sift_f2b_hook_cow_part_blocks_run as sift_rs_f2b_scope_part_blocks;
