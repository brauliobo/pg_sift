use crate::f2::manifest::mf::rt_read::route_check_inner;
use crate::f2::storage::l0::ops::shard_dir::walk::{SlabKind, SlabWalk};
use crate::f2::storage::l0::ops::slab_flush::flush_slab;
use crate::f2::storage::l0::ops::xlog::{l0_describe, l0_redo};
use crate::manifest::pg_io::pg_call_res;
use core::ffi::{c_char, c_void};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::BoundBytes;
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::pg::wal::{WalRecord, WalText};
use sift_pg_base::pg::{LockMode, PartLock};
use sift_pg_sys::pg::XLogReaderState;
pub extern "C" fn sift_l0_xlog_redo(r: &mut XLogReaderState) {
    // SAFETY: PostgreSQL passes the reader at the record to replay; only plain values are alive when the error is raised.
    pg_call_res(None, || l0_redo(unsafe { WalRecord::new(core::ptr::from_mut(r).cast()) }))
}
pub extern "C" fn sift_l0_xlog_desc(buf: &mut sift_abi::ffi::CStringInfoData, r: &mut XLogReaderState) {
    // SAFETY: PostgreSQL passes the text to add to and the reader at the record to describe.
    let (mut text, record) =
        unsafe { (WalText::new(core::ptr::from_mut(buf).cast()), WalRecord::new(core::ptr::from_mut(r).cast())) };
    pg_call_res(None, || text.push(&l0_describe(record.data())))
}
/// Writes the slab of a partition as a part. Raises an error of the server when that fails.
///
/// # Safety
/// `key_lo` points to a key, and `spec` is the layout that the rows of the slab were written with.
pub fn sift_l0_slab_flush_at(
    rel: &sift_abi::HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
    spec: &crate::abi::sift_types::CSiftPartSpec,
    expect_head: u32,
) -> bool {
    pg_call_res(Some(rel), || flush_slab(rel, part_id, key_lo, spec, expect_head))
}
pub fn sift_l0_slab_flush(
    rel: &sift_abi::HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
    spec: &crate::abi::sift_types::CSiftPartSpec,
) -> bool {
    sift_l0_slab_flush_at(rel, part_id, key_lo, spec, INVALID_BLOCK_NUMBER)
}
pub fn sift_l0_slab_is_dir(rel: &sift_abi::HostRel, part_id: u64, blk: u32) -> bool {
    pg_call_res(Some(rel), || Ok(SlabKind::of(rel, part_id as u32, blk)?.directory))
}
pub unsafe extern "C" fn sift_l0_dir_pages(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    anchor: u32,
    visit: unsafe extern "C" fn(*mut c_void, u32, *const c_char),
    ctx: *mut c_void,
) {
    unsafe {
        let rel = &*rel;
        pg_call_res(Some(rel), || {
            SlabWalk::new(rel, part_id as u32, anchor).try_for_each(|page| {
                let page = page?;
                pg_try_call(|| visit(ctx, page.blk, page.bytes().as_ptr().cast()))
            })
        })
    }
}
pub fn sift_l0_lock_range(
    rel: &sift_abi::HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
    key_hi: Option<&BoundBytes>,
) -> Result<sift_f2_manifest::SiftPartitionEntry, sift_host::SiftError> {
    let lock = PartLock::Change.of(rel, part_id).hold(LockMode::EXCLUSIVE)?;
    let (entry, same) = route_check_inner(rel, part_id, key_lo, key_hi)?;
    if same {
        lock.keep();
    }
    Ok(entry)
}
