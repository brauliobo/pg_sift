use super::pack_open::CSiftManifestScopeRef;
use crate::f2::consts::{SIFT_SCOPE_READY, SIFT_SCOPE_SERIALIZABLE, SIFT_SCOPE_SNAPSHOT};

use core::mem::size_of;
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
use super::pg::{ReadinessContext, readiness_context};
use super::storage_rt::{release_made_quiet, sift_f2b_hook_read_manifest_scopes, storage_ref, summary_readiness};
use sift_abi::HostSnap;
use sift_host::SiftError;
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
        let Some(sref) = storage_ref(storage, None, ord)? else { return Ok(false) };
        super::ctree_open_rt::open_summary_ref(
            storage
                .summaries
                .cast::<sift_abi::HostRel>()
                .as_ref()
                .ok_or_else(|| sift_host::SiftError::invariant("summary relation is not open"))?,
            &sref,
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
    let old = sift_f2b_hook_read_manifest_scopes(rel, None)?;
    for (ord, entry) in refs.iter_mut().enumerate() {
        *entry = CSiftManifestScopeRef { scope_ord: ord as u16, ..Default::default() };
    }
    for entry in old {
        if let Some(slot) = refs.get_mut(usize::from(entry.scope_ord)) {
            *slot = entry;
        }
    }
    Ok(())
}
pub unsafe fn sift_f2s_release_made_quiet(rel: *mut HostRel, refs: *mut CSiftManifestScopeRef, nrefs: i32) {
    if refs.is_null() || nrefs <= 0 {
        return;
    }
    unsafe { release_made_quiet(&*rel, sift_pg_base::guard::opt_slice_mut(refs, nrefs as usize)) };
}
impl ReadinessMemoState {
    fn entries(&mut self, epoch: u64) -> &mut HashMap<ReadinessKey, ReadinessVal> {
        if self.epoch != epoch {
            self.map.clear();
            self.epoch = epoch;
        }
        &mut self.map
    }
}

impl ReadinessContext {
    fn evaluate(&self, read: impl FnOnce() -> Result<i32, SiftError>) -> Result<i32, SiftError> {
        if !self.cacheable {
            return read();
        }
        let key = ReadinessKey {
            base_oid: self.base_oid,
            summary_oid: self.summary_oid,
            snap_flags: 1 | (u8::from(self.serializable) << 1) | (u8::from(self.mvcc) << 2),
        };
        let (inval, cid, snap_cid) = (self.invalidation, self.command, self.snapshot_command);
        let hit = READINESS_MEMO.with(|cell| cell.borrow_mut().entries(self.epoch).get(&key).copied());
        if let Some(e) = hit
            && (e.inval, e.cid, e.snap_cid) == (inval, cid, snap_cid)
        {
            return Ok(e.status);
        }
        let status = read()?;
        READINESS_MEMO.with(|cell| {
            cell.borrow_mut().entries(self.epoch).insert(key, ReadinessVal { inval, cid, snap_cid, status });
        });
        Ok(status)
    }
}

pub(crate) fn base_readiness(base: &HostRel, snap: Option<&HostSnap>) -> Result<i32, SiftError> {
    let context = readiness_context(base, None, snap);
    if context.serializable {
        return Ok(SIFT_SCOPE_SERIALIZABLE);
    }
    let Some(snap) = snap.filter(|_| context.mvcc) else {
        return Ok(SIFT_SCOPE_SNAPSHOT);
    };
    context.evaluate(|| super::pg::derived_relations::base_readiness(base, snap))
}

pub(crate) fn derived_readiness(base: &HostRel, summary: &HostRel, snap: Option<&HostSnap>) -> Result<i32, SiftError> {
    let status = base_readiness(base, snap)?;
    if status != SIFT_SCOPE_READY {
        return Ok(status);
    }
    readiness_context(base, Some(summary), snap).evaluate(|| summary_readiness(base, summary))
}
/* ---- 3. am_tail.c ---- */
pub(crate) use super::tail_rt::sift_f2b_hook_relocate_tail_run as sift_rs_f2b_relocate_tail;
