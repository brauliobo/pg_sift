use crate::f2::manifest::mf::rt_read::route_check_inner;
use crate::f2::storage::l0::ops::shard_dir::walk::{SlabKind, SlabWalk};
use crate::f2::storage::l0::ops::slab_flush::flush_slab;
use crate::f2::storage::l0::ops::xlog::{l0_describe, l0_redo};
use core::ffi::{c_char, c_void};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::BoundBytes;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::pg::wal::{WalRecord, WalText};
use sift_pg_base::pg::{LockMode, PartLock};
use sift_pg_sys::pg::XLogReaderState;
pub unsafe extern "C" fn sift_l0_xlog_redo(r: *mut XLogReaderState) {
    // SAFETY: PostgreSQL passes the reader at the record to replay; only plain values are alive when the error is raised.
    unsafe { pg_global::result(|| l0_redo(WalRecord::new(r.cast()))) };
}
pub unsafe extern "C" fn sift_l0_xlog_desc(buf: *mut sift_abi::ffi::CStringInfoData, r: *mut XLogReaderState) {
    // SAFETY: PostgreSQL passes the text to add to and the reader at the record to describe.
    unsafe {
        let (mut text, record) = (WalText::new(buf.cast()), WalRecord::new(r.cast()));
        pg_global::result(|| text.push(&l0_describe(record.data())));
    }
}
/// Writes the slab of a partition as a part. Raises an error of the server when that fails.
///
/// # Safety
/// `key_lo` points to a key, and `spec` is the layout that the rows of the slab were written with.
pub unsafe fn sift_l0_slab_flush_at(
    rel: &sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    spec: *const crate::abi::sift_types::CSiftPartSpec,
    expect_head: u32,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), false, |flushed| {
            *flushed = flush_slab(rel, part_id, &*key_lo.cast(), &*spec, expect_head)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_l0_slab_flush(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    spec: *const crate::abi::sift_types::CSiftPartSpec,
) -> bool {
    unsafe { sift_l0_slab_flush_at(&*rel, part_id, key_lo, spec, INVALID_BLOCK_NUMBER) }
}
pub unsafe fn sift_l0_slab_is_dir(rel: *mut sift_abi::HostRel, part_id: u64, blk: u32) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, false, |directory| {
            *directory = SlabKind::of(&*rel, part_id as u32, blk)?.directory;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_l0_dir_pages(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    anchor: u32,
    visit: unsafe extern "C" fn(*mut c_void, u32, *const c_char),
    ctx: *mut c_void,
) {
    unsafe {
        pg_result(rel, || {
            SlabWalk::new(&*rel, part_id as u32, anchor).try_for_each(|page| {
                let page = page?;
                pg_try_call(|| visit(ctx, page.blk, page.bytes().as_ptr().cast()))
            })
        });
    }
}
/// Locks the partition when it still has this range. `e` gets the one that `key_lo` goes to.
///
/// # Safety
/// `key_lo` points to a key and `key_hi` to one or nowhere, and `e` to room for an entry.
pub unsafe fn sift_l0_lock_range(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    e: *mut c_void,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, false, |same| {
            let lock = PartLock::Change.of(&*rel, part_id).hold(LockMode::EXCLUSIVE)?;
            let key_hi = key_hi.cast::<BoundBytes>().as_ref();
            let (entry, is_same) = route_check_inner(&*rel, part_id, &*key_lo.cast(), key_hi)?;
            e.cast::<sift_f2_manifest::SiftPartitionEntry>().write(entry);
            if is_same {
                lock.keep();
            }
            *same = is_same;
            Ok(())
        })
    }
}
