use crate::store::abi::store_update;
use crate::store::fl::{store_removable_rs, try_freelist_walk, try_store_free_stats};
use crate::store::host::{InspectRuntime, StoreCallback, StoreWal};
use crate::store::ops::prelude::*;
use crate::store::ops::{
    CSiftDirChange, CSiftDirSnapshot, SIFT_META_OFF_FLAGS, SIFT_META_OFF_MAGIC, dir_ptr, meta_ptr,
    try_lock_meta, try_meta_update,
};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
pub unsafe extern "C" fn sift_dir_publish(
    index: *mut sift_abi::HostRel,
    chg: *const CSiftDirChange,
    wt: *mut sift_abi::HostWriteTarget,
) {
    unsafe { store_update(index, chg, true, wt.cast()) };
}
pub unsafe extern "C" fn sift_meta_update(
    index: *mut sift_abi::HostRel,
    fn_cb: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool,
    arg: *mut c_void,
) {
    unsafe { pg_result(index, || try_meta_update(index, fn_cb, arg)) };
}
pub unsafe fn sift_wal_flush_inserted() {
    unsafe { pg_global::result(|| pg_leaf!(StoreWal; n0: 5).try_call()) };
}
pub(crate) fn dir_pin_rs(index: *mut sift_abi::HostRel) -> Result<i32, SiftError> {
    Ok(try_read_buf(index, SIFT_DIRECTORY_BLKNO, 3, 0)?.0)
}
pub unsafe extern "C" fn sift_dir_pin(index: *mut sift_abi::HostRel) -> i32 {
    unsafe {
        pg_result_out(index, INVALID_BUFFER, |out| {
            *out = dir_pin_rs(index)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_dir_version_peek(dirbuf: i32) -> u32 {
    let mut ba = pg_leaf!(InspectRuntime; n0: 2);
    unsafe {
        ba.read();
        ptr::read_volatile(dir_ptr(buf_page_info(dirbuf).page).cast::<u32>())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_meta_flags(index: *mut sift_abi::HostRel) -> u32 {
    unsafe {
        pg_result_out(index, 0u32, |out| {
            if try_rel_nblocks(index)? == 0 {
                return Ok(());
            }
            let b = LockedBuf::new(try_lock_meta(index, PG_BUF_SHARE as i32)?, ptr::null_mut());
            *out = ptr::read_unaligned(
                meta_ptr(buf_page_info(b.buf).page)
                    .add(SIFT_META_OFF_FLAGS)
                    .cast::<u32>(),
            );
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_store_meta_has_flag(
    index: *mut sift_abi::HostRel,
    flag: u32,
) -> bool {
    unsafe {
        pg_result_out(index, false, |out| {
            if try_rel_nblocks(index)? == 0 {
                return Ok(());
            }
            let (b, p) = try_read_buf(index, SIFT_METAPAGE_BLKNO, 1, PG_BUF_SHARE)?;
            let _guard = LockedBuf::new(b, p);
            let m = meta_ptr(p);
            let magic = ptr::read_unaligned(m.add(SIFT_META_OFF_MAGIC).cast::<u32>());
            let fl = ptr::read_unaligned(m.add(SIFT_META_OFF_FLAGS).cast::<u32>());
            *out = magic == SIFT_MAGIC && (fl & flag) != 0;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_alloc(n: c_int) -> *mut CSiftDirSnapshot {
    let sz = size_of::<CSiftDirSnapshot>() + n.max(0) as usize * size_of::<CSiftSegEntry>();
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = crate::common::pg_alloc_aligned(ptr::null_mut(), sz, 8, true)?.cast();
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_copy(snap: *const CSiftDirSnapshot) -> *mut CSiftDirSnapshot {
    unsafe {
        let sz = (*snap).total_bytes();
        pg_global::result_out(ptr::null_mut(), |out| {
            let p = crate::common::pg_alloc_aligned(ptr::null_mut(), sz, 8, false)?;
            sift_pg_base::guard::copy_opt(snap.cast::<u8>(), p, sz);
            let c = &mut *(p.cast::<CSiftDirSnapshot>());
            c.chain = ptr::null_mut();
            c.nchain = 0;
            *out = c;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_dir_free(snap: *mut CSiftDirSnapshot) {
    if !snap.is_null() {
        unsafe {
            if !(*snap).chain.is_null() {
                sift_host_free((*snap).chain);
            }
            sift_host_free(snap);
        }
    }
}
pub unsafe extern "C" fn sift_freelist_walk(
    index: *mut sift_abi::HostRel,
    metabuf: i32,
    visit: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        pg_result(index, || {
            try_freelist_walk(index, metabuf, |blk, exts| {
                let mut empty_fl = [0u32; 2];
                let fl_ptr: *mut u8 = if exts.is_empty() {
                    empty_fl.as_mut_ptr().cast()
                } else {
                    exts.as_ptr().byte_sub(8).cast::<u8>().cast_mut()
                };
                Ok(pg_leaf!(StoreCallback; n0: 12, n1: blk, p0: visit.cast_mut(), p1: fl_ptr, p2: arg)
                    .try_run()?
                    .b0)
            })
        });
    }
}
pub unsafe extern "C" fn sift_store_free_stats(index: *mut sift_abi::HostRel) -> CFreeStats {
    unsafe {
        pg_result_out(index, CFreeStats::default(), |out| {
            *out = try_store_free_stats(index)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_store_space_exclusive(index: *mut sift_abi::HostRel, on: bool) {
    let _ = index;
    SPACE_EXCLUSIVE.store(on, Ordering::Relaxed);
    if !on {
        SPACE_LIMIT.store(INVALID_BLOCK_NUMBER, Ordering::Relaxed);
    }
}
pub unsafe extern "C" fn sift_store_removable(index: *mut sift_abi::HostRel, xid: u64) -> bool {
    store_removable_rs(index, xid)
}
#[cfg(feature = "testing")]
pub(crate) fn f1c_test_sigkill_rs(kind: i32, msg_kind: i32, arg0: i32, _arg1: i32) {
    if msg_kind == 0 || msg_kind == 4 {
        let msg = if msg_kind == 0 {
            format!("sift test: space crash phase {arg0}")
        } else {
            format!("sift test: crash after the segment {arg0} of a pass that clears liveness bits")
        };
        let _ = try_raise_ereport(crate::store::host::PG_ELEVEL_LOG, 0, &msg, None, None);
        unsafe { sift_wal_flush_inserted() };
        libc_kill_self();
    } else {
        let msg = if msg_kind == 1 {
            format!(
                "sift test: fault {kind} after the pages of the chain of directory update {arg0}"
            )
        } else {
            format!(
                "sift test: fault {kind} {} directory update {arg0}",
                if msg_kind == 3 { "after" } else { "before" }
            )
        };
        let _ = try_raise_ereport(crate::store::host::PG_ELEVEL_LOG, 0, &msg, None, None);
        let mut qa = pg_leaf!(InspectRuntime; n0: 12);
        unsafe { qa.read() };
        if qa.b2 {
            let _ = unsafe { pg_leaf!(StoreWal; n0: 5, b0: true, u0: qa.u0).try_call() };
        }
        if kind == 1 {
            f1c_test_fault_error(false, arg0);
        }
        libc_kill_self();
    }
}
#[cfg(feature = "testing")]
pub(crate) fn libc_kill_self() {
    unsafe { crate::pg::externs::kill(std::process::id() as i32, 9) };
}
#[cfg(feature = "testing")]
pub(crate) fn f1c_test_fault_error(after: bool, updates: i32) {
    let msg = format!(
        "sift test: error {} directory update {updates}",
        if after { "after" } else { "before" }
    );
    unsafe {
        pg_global::result(|| {
            try_raise_ereport(
                PG_ELEVEL_ERROR,
                crate::store::host::PG_ERRCODE_OPERATOR_INTERVENTION,
                &msg,
                None,
                None,
            )
        });
    }
}
#[cfg(feature = "testing")]
pub extern "C" fn sift_store_dir_test_chain_point() {
    let mut kind = 0;
    let mut updates = 0;
    if sift_rs_f1_dir_test_chain_point(&mut kind, &mut updates) {
        f1c_test_sigkill_rs(kind, 1, updates, 0);
    }
}
#[cfg(feature = "testing")]
pub extern "C" fn sift_store_dir_test_leave(publish: bool) {
    let mut updates = 0;
    if unsafe { sift_rs_f1_dir_test_leave(publish, &mut updates) } == 1 {
        f1c_test_fault_error(true, updates);
    }
}
#[cfg(feature = "testing")]
pub extern "C" fn sift_store_dir_test_point(after: bool) {
    let mut kind = 0;
    let mut msg_kind = 0;
    let mut updates = 0;
    if sift_rs_f1_dir_test_point(after, &mut kind, &mut msg_kind, &mut updates) {
        f1c_test_sigkill_rs(kind, msg_kind, updates, 0);
    }
}
