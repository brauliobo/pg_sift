pub use crate::f2::scope::store::common::CScopeChunkExtent;
use crate::scope::store::chunk::cow::CScopeCowSpan;
use crate::scope::store::pack_open::CSiftManifestScopeRef;
use core::ffi::c_void;
use core::mem::size_of;
use core::slice;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::crc32c;
const _: () = assert!(size_of::<CScopeChunkExtent>() == 24);
use crate::scope::store::cow::ext_rt::{
    SiftF2bHookCowMoveChunkRunArgs, SiftF2bHookCowPublishBorrowedRunArgs,
    sift_f2b_hook_cow_move_chunk_run, sift_f2b_hook_cow_obj_limit,
    sift_f2b_hook_cow_publish_borrowed_run,
};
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
            slice::from_raw_parts(
                exts as *const u8,
                (nextents as usize) * size_of::<CScopeChunkExtent>(),
            )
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
        let sub = if lo > 0 {
            *span_borrowed.add(lo - 1)
        } else {
            0
        };
        off - sub
    }
}
pub(crate) fn sift_f2s_obj_limit() -> u64 {
    sift_f2b_hook_cow_obj_limit()
}
pub(crate) use crate::scope::store::cow::ext_rt::{
    sift_f2b_hook_cow_obj_append as sift_rs_f2b_obj_append,
    sift_f2b_hook_cow_obj_close as sift_rs_f2b_obj_close,
    sift_f2b_hook_cow_obj_init as sift_rs_f2b_obj_init,
    sift_f2b_hook_cow_obj_read as sift_rs_f2b_obj_read,
    sift_f2b_hook_cow_reserve_pub as sift_rs_f2b_reserve_publication,
};
pub(crate) use crate::scope::store::cow::root_rt::sift_f2b_hook_cow_write_object_run as sift_rs_f2b_write_object;
pub(crate) struct SiftRsF2bPublishBorrowedObjectArgs<'a0, 'a1> {
    pub(crate) storage: *const c_void,
    pub(crate) ord: i32,
    pub(crate) old: *const c_void,
    pub(crate) out: *mut c_void,
    pub(crate) smeta_flags: u32,
    pub(crate) allow_borrow: bool,
    pub(crate) sref: *mut CSiftManifestScopeRef,
    pub(crate) summary: *mut c_void,
    pub(crate) started: u64,
    pub(crate) written_out: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f2b_publish_borrowed_object(
    SiftRsF2bPublishBorrowedObjectArgs {
        storage,
        ord,
        old,
        out,
        smeta_flags,
        allow_borrow,
        sref,
        summary,
        started,
        written_out,
        err,
    }: SiftRsF2bPublishBorrowedObjectArgs<'_, '_>,
) -> SiftStatus {
    crate::scope::store::run_eb(err, |eb| unsafe {
        sift_f2b_hook_cow_publish_borrowed_run(SiftF2bHookCowPublishBorrowedRunArgs {
            st_ptr: storage,
            ord,
            old_ptr: old.cast(),
            out: out.cast(),
            fl: smeta_flags,
            ab: allow_borrow,
            sref,
            sm: summary,
            started,
            wr: written_out,
            err: eb,
        })
    })
}
pub(crate) use crate::scope::store::cow::ext_rt::{
    sift_f2b_hook_cow_extent_open_run as sift_rs_f2b_scope_extent_open,
    sift_f2b_hook_cow_extent_read_run as sift_rs_f2b_scope_extent_read,
    sift_f2b_hook_cow_root_read_run as sift_rs_f2b_scope_root_read,
    sift_f2b_hook_cow_write_root_hdr_run as sift_rs_f2b_write_root_header,
};
pub(crate) struct SiftRsF2bMoveChunkArgs<'a0, 'a1> {
    pub(crate) rel: *mut HostRel,
    pub(crate) ord: i32,
    pub(crate) slot: u32,
    pub(crate) gen_id: u64,
    pub(crate) header: u32,
    pub(crate) cut: u32,
    pub(crate) to: *const c_void,
    pub(crate) nto: i32,
    pub(crate) root_to: *const c_void,
    pub(crate) nroot_to: i32,
    pub(crate) applied_out: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f2b_move_chunk(
    SiftRsF2bMoveChunkArgs {
        rel,
        ord,
        slot,
        gen_id,
        header,
        cut,
        to,
        nto,
        root_to,
        nroot_to,
        applied_out,
        err,
    }: SiftRsF2bMoveChunkArgs<'_, '_>,
) -> SiftStatus {
    crate::scope::store::run_eb(err, |eb| unsafe {
        sift_f2b_hook_cow_move_chunk_run(SiftF2bHookCowMoveChunkRunArgs {
            rel,
            ord,
            sl: slot,
            gen_id,
            hdr: header,
            cut,
            to,
            nto,
            rto: root_to.cast(),
            nrto: nroot_to,
            app_out: applied_out,
            err: eb,
        })
    })
}
pub(crate) use crate::scope::store::cow::ext_rt::sift_f2b_hook_cow_part_blocks_run as sift_rs_f2b_scope_part_blocks;
