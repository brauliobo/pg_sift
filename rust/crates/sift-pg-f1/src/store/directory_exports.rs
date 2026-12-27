//! Split companion module for `core_f1_store_abi.rs`.

use crate::store::fl_ops::{
    freelist_walk_rs, store_free_below_rs, store_free_profile_rs, store_free_stats_rs,
    store_removable_rs,
};
use crate::store::host::{InspectRuntime, StoreCallback, StoreWal};
use crate::store::store_ops::prelude::*;
use crate::store::store_ops::{
    CSiftDirChange, CSiftDirSnapshot, SIFT_META_OFF_FLAGS, SIFT_META_OFF_MAGIC, dir_ptr,
    inval_mapping_rs, lock_meta_rs, meta_ptr, meta_update_rs,
};
use sift_pg_base::pg::frame::pg_rs_call_out;
use sift_pg_base::pg_leaf;

use crate::store::store_abi::store_update;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_publish(
    index: *mut sift_abi::HostRel,
    chg: *const CSiftDirChange,
    wt: *mut c_void,
) {
    unsafe { store_update(index, chg, true, wt) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_meta_update(
    index: *mut sift_abi::HostRel,
    fn_cb: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool,
    arg: *mut c_void,
) {
    unsafe { pg_rs_call(index, |eb| meta_update_rs(index, fn_cb, arg, eb)) };
}

pub unsafe fn sift_wal_flush_inserted() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut a = pg_leaf!(StoreWal; n0: 5);
            a.call(eb)
        });
    }
}

pub unsafe fn invalidate_mapping(index: *mut sift_abi::HostRel) {
    unsafe { pg_rs_call(index, |eb| inval_mapping_rs(index, eb)) };
}

pub(crate) unsafe fn dir_pin_rs(
    index: *mut sift_abi::HostRel,
    out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut b = INVALID_BUFFER;
    let mut _p = ptr::null_mut();
    let mut cond = false;
    let st = {
        read_buf_op(
            index,
            SIFT_DIRECTORY_BLKNO,
            3,
            INVALID_BUFFER,
            0,
            &mut b,
            &mut _p,
            &mut cond,
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = b };
    }
    st
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_pin(index: *mut sift_abi::HostRel) -> i32 {
    let mut b = INVALID_BUFFER;
    let mut _p = ptr::null_mut();
    let mut cond = false;
    unsafe {
        pg_rs_call(index, |eb| {
            read_buf_op(
                index,
                SIFT_DIRECTORY_BLKNO,
                3,
                INVALID_BUFFER,
                0,
                &mut b,
                &mut _p,
                &mut cond,
                eb,
            )
        });
    }
    b
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_version_peek(dirbuf: i32) -> u32 {
    let mut ba = pg_leaf!(InspectRuntime; n0: 2);
    unsafe { ba.read() };
    unsafe { ptr::read_volatile(dir_ptr(buf_page_info(dirbuf).page).cast::<u32>()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_meta_flags(index: *mut sift_abi::HostRel) -> u32 {
    let mut f = 0u32;
    unsafe {
        pg_rs_call(index, |eb| {
            let mut nblks = 0u32;
            let st = rel_nblocks(index, &mut nblks, eb);
            if !st.is_ok() || nblks == 0 {
                return st;
            }
            let mut b = INVALID_BUFFER;
            let st = lock_meta_rs(index, PG_BUF_SHARE as i32, &mut b, eb);
            if st.is_ok() {
                f = ptr::read_unaligned(
                    meta_ptr(buf_page_info(b).page)
                        .add(SIFT_META_OFF_FLAGS)
                        .cast::<u32>(),
                );
                UnlockReleaseBuffer(b);
            }
            st
        });
    }
    f
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_meta_has_flag(
    index: *mut sift_abi::HostRel,
    flag: u32,
) -> bool {
    let mut on = false;
    unsafe {
        pg_rs_call(index, |eb| {
            let mut nblks = 0u32;
            let st = rel_nblocks(index, &mut nblks, eb);
            if !st.is_ok() || nblks == 0 {
                return st;
            }
            match crate::store::host::read_buf_mode(index, SIFT_METAPAGE_BLKNO, 1, PG_BUF_SHARE, eb)
            {
                Ok((b, p)) => {
                    let m = meta_ptr(p);
                    let magic = ptr::read_unaligned(m.add(SIFT_META_OFF_MAGIC).cast::<u32>());
                    let fl = ptr::read_unaligned(m.add(SIFT_META_OFF_FLAGS).cast::<u32>());
                    on = magic == SIFT_MAGIC && (fl & flag) != 0;
                    UnlockReleaseBuffer(b);
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
    on
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_alloc(n: c_int) -> *mut CSiftDirSnapshot {
    let mut out = ptr::null_mut();
    let sz = size_of::<CSiftDirSnapshot>() + n.max(0) as usize * size_of::<CSiftSegEntry>();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let p = sift_host_alloc(ptr::null_mut(), ptr::null_mut(), sz, 8, true, eb);
            if p.is_null() {
                return SiftStatus::ErrOom;
            }
            out = p.cast();
            SiftStatus::Ok
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_copy(snap: *const CSiftDirSnapshot) -> *mut CSiftDirSnapshot {
    let mut out = ptr::null_mut();
    unsafe {
        let sz = (*snap).total_bytes();
        pg_rs_call(ptr::null_mut(), |eb| {
            let p = sift_host_alloc(ptr::null_mut(), ptr::null_mut(), sz, 8, false, eb);
            if p.is_null() {
                return SiftStatus::ErrOom;
            }
            ptr::copy_nonoverlapping(snap.cast::<u8>(), p.cast::<u8>(), sz);
            let c = &mut *(p.cast::<CSiftDirSnapshot>());
            c.chain = ptr::null_mut();
            c.nchain = 0;
            out = c;
            SiftStatus::Ok
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_free(snap: *mut CSiftDirSnapshot) {
    if !snap.is_null() {
        unsafe {
            if !(*snap).chain.is_null() {
                sift_host_free((*snap).chain.cast());
            }
            sift_host_free(snap.cast());
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_freelist_walk(
    index: *mut sift_abi::HostRel,
    metabuf: i32,
    visit: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            freelist_walk_rs(
                index,
                metabuf,
                |blk, exts, ebuf| {
                    let mut a = pg_leaf!(StoreCallback; n0: 12, n1: blk, p0: visit.cast_mut());
                    // Reconstruct a minimal pointer to the on-page `SiftFreeListData`: `exts` sits 8 bytes after it.
                    let fl_ptr = if exts.is_empty() {
                        buf_page_info(metabuf).page.cast() // safe fallback only when n==0; construct stack dummy
                    } else {
                        exts.as_ptr().byte_sub(8).cast_mut().cast()
                    };
                    let mut empty_fl = [0u32; 2];
                    a.p1 = if exts.is_empty() {
                        empty_fl.as_mut_ptr().cast()
                    } else {
                        fl_ptr
                    };
                    a.p2 = arg;
                    let st = a.call(ebuf);
                    if st.is_ok() { Ok(a.b0) } else { Err(st) }
                },
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_free_stats(index: *mut sift_abi::HostRel) -> CFreeStats {
    unsafe {
        pg_rs_call_out(index, CFreeStats::default(), |out, eb| {
            store_free_stats_rs(index, out, eb)
        })
    }
}

pub unsafe fn sift_store_free_below(
    index: *mut sift_abi::HostRel,
    limit: u32,
    min_run: u32,
) -> i64 {
    unsafe {
        pg_rs_call_out(index, 0i64, |out, eb| {
            store_free_below_rs(index, limit, min_run, out, eb)
        })
    }
}

pub unsafe fn sift_store_space_exclusive(index: *mut sift_abi::HostRel, on: bool) {
    let _ = index;
    space_exclusive.store(on, Ordering::Relaxed);
    if !on {
        space_limit.store(INVALID_BLOCK_NUMBER, Ordering::Relaxed);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_removable(index: *mut sift_abi::HostRel, xid: u64) -> bool {
    store_removable_rs(index, xid)
}

pub unsafe fn sift_store_free_profile(index: *mut sift_abi::HostRel, min_run: u32) -> *mut c_void {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            store_free_profile_rs(index, min_run, out, eb)
        })
    }
}

#[cfg(feature = "testing")]
pub(crate) fn f1c_test_sigkill_rs(kind: i32, msg_kind: i32, arg0: i32, _arg1: i32) {
    let mut eb = SiftErrBuf::zeroed();
    if msg_kind == 0 || msg_kind == 4 {
        let msg = if msg_kind == 0 {
            format!("sift test: space crash phase {arg0}")
        } else {
            format!("sift test: crash after the segment {arg0} of a pass that clears liveness bits")
        };
        let _ = raise_ereport(
            crate::store::host::PG_ELEVEL_LOG,
            0,
            &msg,
            None,
            None,
            &mut eb,
        );
        unsafe { sift_wal_flush_inserted() };
        // SAFETY: test-only intentional SIGKILL crash injection.
        unsafe { libc_kill_self() };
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
        let _ = raise_ereport(
            crate::store::host::PG_ELEVEL_LOG,
            0,
            &msg,
            None,
            None,
            &mut eb,
        );
        let mut qa = pg_leaf!(InspectRuntime; n0: 12);
        unsafe { qa.read() };
        if qa.b2 {
            let mut fa = pg_leaf!(StoreWal; n0: 5, b0: true, u0: qa.u0);
            let _ = unsafe { fa.call(&mut eb) };
        }
        if kind == 1 {
            f1c_test_fault_error(false, arg0);
        }
        // SAFETY: test-only intentional SIGKILL crash injection.
        unsafe { libc_kill_self() };
    }
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn libc_kill_self() {
    // SAFETY: sends SIGKILL (9) to self for crash-recovery testing.
    unsafe { crate::pg::externs::kill(std::process::id() as c_int, 9) };
}

#[cfg(feature = "testing")]
pub(crate) fn f1c_test_fault_error(after: bool, updates: i32) {
    let msg = format!(
        "sift test: error {} directory update {updates}",
        if after { "after" } else { "before" }
    );
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            raise_ereport(
                PG_ELEVEL_ERROR,
                crate::store::host::PG_ERRCODE_OPERATOR_INTERVENTION,
                &msg,
                None,
                None,
                eb,
            )
        });
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_store_dir_test_chain_point() {
    let mut kind = 0;
    let mut updates = 0;
    if unsafe { sift_rs_f1_dir_test_chain_point(&mut kind, &mut updates) } {
        f1c_test_sigkill_rs(kind, 1, updates, 0);
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_store_dir_test_leave(publish: bool) {
    let mut updates = 0;
    if unsafe { sift_rs_f1_dir_test_leave(publish, &mut updates) } == 1 {
        f1c_test_fault_error(true, updates);
    }
}

#[cfg(feature = "testing")]
pub fn sift_store_dir_test_books() {
    let mut updates = 0;
    if unsafe { sift_rs_f1_dir_test_books(&mut updates) } == 1 {
        f1c_test_fault_error(true, updates);
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_store_dir_test_point(after: bool) {
    let mut kind = 0;
    let mut msg_kind = 0;
    let mut updates = 0;
    if unsafe { sift_rs_f1_dir_test_point(after, &mut kind, &mut msg_kind, &mut updates) } {
        f1c_test_sigkill_rs(kind, msg_kind, updates, 0);
    }
}
