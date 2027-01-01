use super::host_pfree;
use super::pack_open::CSiftManifestScopeRef;
use crate::f2::consts::{SIFT_SCOPE_READY, SIFT_SCOPE_SERIALIZABLE, SIFT_SCOPE_SNAPSHOT};

use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
pub use sift_pg_f2_storage::host::CSiftScopeStorage;
use std::cell::RefCell;
use std::collections::HashMap;
const _: () = assert!(size_of::<CSiftScopeStorage>() == 40);
#[derive(Copy, Clone, Eq, PartialEq, Hash)]
struct ReadinessKey {
    base_oid: u32,
    summary_oid: u32,
    snap_flags: u8,
}
#[derive(Copy, Clone)]
struct ReadinessVal {
    inval: u64,
    cid: u32,
    snap_cid: u32,
    status: i32,
}
struct ReadinessMemoState {
    epoch: u64,
    map: HashMap<ReadinessKey, ReadinessVal>,
}
sift_pg_base::pg_backend_local! {
    static READINESS_MEMO: RefCell<ReadinessMemoState> = RefCell::new(ReadinessMemoState {
        epoch: 0,
        map: HashMap::new(),
    });
}
use super::storage_rt::{
    release_made_quiet, sift_f2b_hook_read_manifest_scopes, sift_f2b_hook_readiness_env,
    sift_f2b_hook_readiness_eval_uncached, storage_ref,
};
/* ---- 1. build_scan.c ---- */
pub(crate) use super::storage_rt::sift_f2b_hook_snapshot_run as sift_rs_f2b_snapshot;
/* ---- 2. storage.c ---- */
pub(crate) unsafe fn storage_open(
    storage: &CSiftScopeStorage,
    ord: i32,
    meta: &mut crate::cube::abi::SiftScopeMetaC,
    flags: u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let sref = storage_ref(storage, ptr::null(), ord)?;
        if sref.is_null() {
            return Ok(false);
        }
        super::ctree_open_rt::open_summary_ref(
            storage.summaries.cast::<sift_abi::HostRel>().as_ref(),
            &*sref,
            meta,
            flags,
        )?;
        Ok(true)
    }
}
pub(crate) use super::storage_rt::sift_f2b_hook_write_sections_run as sift_rs_f2b_write_sections;
pub(crate) unsafe fn expected_refs(
    rel: &HostRel,
    refs: &mut [CSiftManifestScopeRef],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut old, mut count) = (ptr::null_mut(), 0);
        sift_f2b_hook_read_manifest_scopes(rel, &mut old, &mut count)?;
        for (ord, entry) in refs.iter_mut().enumerate() {
            *entry = CSiftManifestScopeRef { scope_ord: ord as u16, ..Default::default() };
        }
        for &entry in sift_pg_base::guard::opt_slice(old, count.max(0) as usize) {
            if let Some(slot) = refs.get_mut(usize::from(entry.scope_ord)) {
                *slot = entry;
            }
        }
        host_pfree(old);
        Ok(())
    }
}
pub unsafe fn sift_f2s_release_made_quiet(rel: *mut HostRel, refs: *mut CSiftManifestScopeRef, nrefs: i32) {
    if refs.is_null() || nrefs <= 0 {
        return;
    }
    unsafe { release_made_quiet(&*rel, sift_pg_base::guard::opt_slice_mut(refs, nrefs as usize)) };
}
fn readiness_memo_eval_with_env(
    base: &sift_abi::HostRel,
    summary: Option<&sift_abi::HostRel>,
    snap: Option<&sift_abi::HostSnap>,
    is_ser: bool,
    is_mvcc: bool,
    has_memo: bool,
    epoch: u64,
    base_oid: u32,
    sum_oid: u32,
    inval: u64,
    cid: u32,
    snap_cid: u32,
) -> Result<i32, sift_host::SiftError> {
    let key = ReadinessKey {
        base_oid,
        summary_oid: sum_oid,
        snap_flags: u8::from(!snap.is_none()) | (u8::from(is_ser) << 1) | (u8::from(is_mvcc) << 2),
    };
    if has_memo {
        let hit = READINESS_MEMO.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.epoch != epoch {
                st.map.clear();
                st.epoch = epoch;
            }
            st.map.get(&key).and_then(|e| {
                if e.inval == inval && e.cid == cid && e.snap_cid == snap_cid { Some(e.status) } else { None }
            })
        });
        if let Some(status) = hit {
            return Ok(status);
        }
    }
    let status = {
        let mut __ho_val = SIFT_SCOPE_READY;
        let output = &mut __ho_val;
        (unsafe {
            sift_f2b_hook_readiness_eval_uncached(
                base.as_ptr(),
                summary.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
                snap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
                output,
            )
        })
        .map(|()| __ho_val)
    }?;
    if has_memo {
        READINESS_MEMO.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.epoch != epoch {
                st.map.clear();
                st.epoch = epoch;
            }
            st.map.insert(key, ReadinessVal { inval, cid, snap_cid, status });
        });
    }
    Ok(status)
}
fn readiness_memo_eval(
    base: &sift_abi::HostRel,
    summary: &sift_abi::HostRel,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<i32, sift_host::SiftError> {
    let (mut is_ser, mut is_mvcc, mut has_memo) = (false, false, false);
    let (mut epoch, mut inval) = (0u64, 0u64);
    let (mut base_oid, mut sum_oid, mut cid, mut snap_cid) = (0u32, 0u32, 0u32, 0u32);
    unsafe {
        sift_f2b_hook_readiness_env(
            base,
            summary.as_ptr().cast(),
            snap,
            &mut is_ser,
            &mut is_mvcc,
            &mut has_memo,
            &mut epoch,
            &mut base_oid,
            &mut sum_oid,
            &mut inval,
            &mut cid,
            &mut snap_cid,
        );
    }
    readiness_memo_eval_with_env(
        base,
        Some(summary),
        snap,
        is_ser,
        is_mvcc,
        has_memo,
        epoch,
        base_oid,
        sum_oid,
        inval,
        cid,
        snap_cid,
    )
}
pub(crate) unsafe fn base_readiness(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
) -> Result<i32, sift_host::SiftError> {
    let (mut is_ser, mut is_mvcc, mut has_memo) = (false, false, false);
    let (mut epoch, mut inval) = (0u64, 0u64);
    let (mut bo, mut so, mut cid, mut scid) = (0u32, 0u32, 0u32, 0u32);
    unsafe {
        sift_f2b_hook_readiness_env(
            &*rel,
            ptr::null_mut(),
            snap.cast::<sift_abi::HostSnap>().as_ref(),
            &mut is_ser,
            &mut is_mvcc,
            &mut has_memo,
            &mut epoch,
            &mut bo,
            &mut so,
            &mut inval,
            &mut cid,
            &mut scid,
        );
    }
    let status = if is_ser {
        SIFT_SCOPE_SERIALIZABLE
    } else if snap.is_null() || !is_mvcc {
        SIFT_SCOPE_SNAPSHOT
    } else {
        readiness_memo_eval_with_env(
            unsafe { &*rel },
            None,
            unsafe { snap.cast::<sift_abi::HostSnap>().as_ref() },
            is_ser,
            is_mvcc,
            has_memo,
            epoch,
            bo,
            so,
            inval,
            cid,
            scid,
        )?
    };
    Ok(status)
}
pub(crate) unsafe fn derived_readiness(
    base: &sift_abi::HostRel,
    summary: &sift_abi::HostRel,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<i32, sift_host::SiftError> {
    let status = unsafe { base_readiness(base.as_ptr(), snap.map_or(::core::ptr::null_mut(), |r| r.as_ptr())) }?;
    if status != SIFT_SCOPE_READY {
        return Ok(status);
    }
    readiness_memo_eval(base, summary, snap)
}
/* ---- 3. am_tail.c ---- */
pub(crate) use super::tail_rt::sift_f2b_hook_relocate_tail_run as sift_rs_f2b_relocate_tail;
