use crate::store::fl::{store_removable_rs, try_freelist_walk, try_store_free_stats};
use crate::store::host::{InspectRuntime, StoreCallback, StoreWal};
use crate::store::ops::prelude::*;
use crate::store::ops::{
    CSiftDirChange, CSiftDirSnapshot, SIFT_META_OFF_FLAGS, SIFT_META_OFF_MAGIC, try_lock_meta, try_meta_update,
};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::pg_entry;
use sift_pg_base::pg_leaf;
pub fn sift_dir_publish(index: &sift_abi::HostRel, chg: &CSiftDirChange, wt: Option<&sift_abi::HostWriteTarget>) {
    crate::common::rel_result(Some(index), || crate::store::upd_run::try_store_update(index, chg, None, true, wt));
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_meta_update(
    index: *mut sift_abi::HostRel,
    fn_cb: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool,
    arg: *mut c_void,
) {
    unsafe {
        pg_result(index, || {
            try_meta_update(&*index, |meta| {
                Ok(pg_leaf!(StoreCallback; p2: arg, p1: ptr::from_mut(meta), p0: fn_cb as *mut u8, n1: 0, n0: 10)
                    .try_run()?
                    .b0)
            })
            .map(drop)
        })
    };
}
pub fn sift_wal_flush_inserted() {
    crate::common::global_result(|| crate::store::host::store_wal(pg_leaf!(StoreWal; n0: 5)).map(drop));
}
pub(crate) fn dir_pin_rs(index: &sift_abi::HostRel) -> Result<i32, SiftError> {
    Ok(try_read_buf(index, SIFT_DIRECTORY_BLKNO, 3, 0)?.into_buffer())
}
#[pg_entry(abi = "C", relation = index)]
pub fn sift_dir_pin(index: &sift_abi::HostRel) -> Result<i32, SiftError> {
    dir_pin_rs(index)
}
pub extern "C" fn sift_dir_version_peek(dirbuf: i32) -> u32 {
    let mut ba = pg_leaf!(InspectRuntime; n0: 2);
    unsafe {
        ba.read();
        ptr::read_volatile(buf_page_info(dirbuf).pinned_bytes().as_ptr().add(SIFT_PAGE_DATA_OFFSET).cast::<u32>())
    }
}
#[pg_entry(abi = "C", relation = index)]
#[unsafe(no_mangle)]
pub fn sift_store_meta_flags(index: &sift_abi::HostRel) -> Result<u32, SiftError> {
    if try_rel_nblocks(index)? == 0 {
        return Ok(0);
    }
    let b = try_lock_meta(index, PG_BUF_SHARE as i32)?;
    Ok(sift_abi::bytes::u32_at(b.bytes(), SIFT_PAGE_DATA_OFFSET + SIFT_META_OFF_FLAGS))
}
pub fn sift_store_meta_has_flag(index: &sift_abi::HostRel, flag: u32) -> bool {
    crate::common::rel_result_out(Some(index), false, |out| {
        if try_rel_nblocks(index)? == 0 {
            return Ok(());
        }
        let guard = try_read_buf(index, SIFT_METAPAGE_BLKNO, 1, PG_BUF_SHARE)?;
        let m = &guard.bytes()[SIFT_PAGE_DATA_OFFSET..];
        let magic = sift_abi::bytes::u32_at(m, SIFT_META_OFF_MAGIC);
        let fl = sift_abi::bytes::u32_at(m, SIFT_META_OFF_FLAGS);
        *out = magic == SIFT_MAGIC && (fl & flag) != 0;
        Ok(())
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_dir_alloc(n: c_int) -> *mut CSiftDirSnapshot {
    let sz = size_of::<CSiftDirSnapshot>() + n.max(0) as usize * size_of::<CSiftSegEntry>();
    crate::common::global_result_out(ptr::null_mut(), |out| {
        *out = crate::common::pg_alloc_aligned(None, sz, 8, true)?.as_mut_ptr().cast();
        Ok(())
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_copy(snap: *const CSiftDirSnapshot) -> *mut CSiftDirSnapshot {
    unsafe {
        let sz = (*snap).total_bytes();
        pg_global::result_out(ptr::null_mut(), |out| {
            let p = crate::common::pg_alloc_aligned(None, sz, 8, false)?.as_mut_ptr().cast::<u8>();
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
pub extern "C" fn sift_freelist_walk(
    index: &sift_abi::HostRel,
    metabuf: i32,
    visit: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
    arg: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
) {
    let visit = visit.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
    let arg = arg.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
    crate::common::rel_result(Some(index), || {
        try_freelist_walk(index, metabuf, |blk, fl, _| {
            Ok(crate::store::host::store_callback(
                pg_leaf!(StoreCallback; n0: 12, n1: blk, p0: visit, p1: fl.as_ptr().cast_mut(), p2: arg),
            )?
            .b0)
        })
    });
}
pub unsafe extern "C" fn sift_store_free_stats(index: *mut sift_abi::HostRel) -> CFreeStats {
    unsafe {
        pg_result_out(index, CFreeStats::default(), |out| {
            *out = try_store_free_stats(&*index)?;
            Ok(())
        })
    }
}
pub fn sift_store_space_exclusive(on: bool) {
    SPACE_EXCLUSIVE.store(on, Ordering::Relaxed);
    if !on {
        SPACE_LIMIT.store(INVALID_BLOCK_NUMBER, Ordering::Relaxed);
    }
}
pub fn sift_store_removable(index: &sift_abi::HostRel, xid: u64) -> bool {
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
        crate::common::global_result(|| try_raise_ereport(crate::store::host::PG_ELEVEL_LOG, 0, &msg, None, None));
        sift_wal_flush_inserted();
        libc_kill_self();
    } else {
        let msg = if msg_kind == 1 {
            format!("sift test: fault {kind} after the pages of the chain of directory update {arg0}")
        } else {
            format!(
                "sift test: fault {kind} {} directory update {arg0}",
                if msg_kind == 3 { "after" } else { "before" }
            )
        };
        crate::common::global_result(|| try_raise_ereport(crate::store::host::PG_ELEVEL_LOG, 0, &msg, None, None));
        let qa = crate::store::host::inspect_runtime(pg_leaf!(InspectRuntime; n0: 12));
        if qa.b2 {
            crate::common::global_result(|| {
                crate::store::host::store_wal(pg_leaf!(StoreWal; n0: 5, b0: true, u0: qa.u0)).map(|_| ())
            });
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
    let msg = format!("sift test: error {} directory update {updates}", if after { "after" } else { "before" });
    crate::common::global_result(|| {
        try_raise_ereport(PG_ELEVEL_ERROR, crate::store::host::PG_ERRCODE_OPERATOR_INTERVENTION, &msg, None, None)
    });
}
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_store_dir_test_chain_point() {
    let mut kind = 0;
    let mut updates = 0;
    if sift_rs_f1_dir_test_chain_point(&mut kind, &mut updates) {
        f1c_test_sigkill_rs(kind, 1, updates, 0);
    }
}
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_store_dir_test_leave(publish: bool) {
    if let Some(updates) = sift_rs_f1_dir_test_leave(publish) {
        f1c_test_fault_error(true, updates);
    }
}
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_store_dir_test_point(after: bool) {
    let mut kind = 0;
    let mut msg_kind = 0;
    let mut updates = 0;
    if sift_rs_f1_dir_test_point(after, &mut kind, &mut msg_kind, &mut updates) {
        f1c_test_sigkill_rs(kind, msg_kind, updates, 0);
    }
}
