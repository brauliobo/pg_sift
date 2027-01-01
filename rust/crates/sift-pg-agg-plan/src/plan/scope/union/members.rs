//! The members of one scope key, read whole instead of asked for one by one.
use crate::hooks::{cachebudget_evict_sift_cache_tick, sift_scope_changed, sift_scope_members, sift_scope_take};
use crate::plan::abi::scope::{CSiftScopeLeg, CSiftScopeUnionProbe};
use crate::plan::host::scope::summary;
use crate::plan::join::lookup_found::CSiftConnKeys;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg_leaf::PG_LOCK_ACCESS_SHARE;
use core::ffi::c_int;
use core::ptr::NonNull;
use sift_abi::ffi::CSiftConnStamp;
use sift_abi::{HostMemCtx, HostSnap, PgNode, SiftErrBuf, SiftStatus};
use sift_col_api::SIFT_SCOPE_JOURNALS;
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::OpenRel;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx, pg_try_call};
use sift_pg_base::zero::FromZeros;
use sift_scope_plan::union_probe::{Membership, member_lookup, sorted_subset_with_dirty};

const UNION_MEMBER_SLOTS: u64 = 8;

/// `ApUnionMemberMemo`: a member set that later statements find again.
#[repr(C)]
#[derive(Debug)]
struct CUnionMemberMemo {
    cx: *mut HostMemCtx,
    used: u64,
    index: u32,
    ord: i32,
    key: i64,
    legs: [CSiftScopeLeg; 2],
    stamp: [CSiftConnStamp; SIFT_SCOPE_JOURNALS],
    n: u32,
    members: *mut i64,
}

fn same_legs(a: &[CSiftScopeLeg; 2], b: &[CSiftScopeLeg; 2]) -> bool {
    let columns = |leg: &CSiftScopeLeg| {
        let via = (leg.via_rel, leg.via_join, leg.via_member, leg.via_btree);
        (leg.rel, leg.member, leg.key, leg.btree, via)
    };
    a.iter().map(columns).eq(b.iter().map(columns))
}

/// Sorted members, and the sorted ones of which another transaction or this one has changed the rows since.
#[derive(Debug)]
pub(crate) struct KeyMembers {
    members: Vec<i64>,
    changed: Vec<i64>,
}

impl KeyMembers {
    /// `None` for a member with changed rows.
    pub(crate) fn contains(&self, member: i64) -> Option<bool> {
        match member_lookup(&self.members, &self.changed, member) {
            Membership::Present => Some(true),
            Membership::Absent => Some(false),
            Membership::Changed => None,
        }
    }

    /// Whether every one of the sorted `live` is a member; `probe` answers for those with changed rows.
    pub(crate) fn cover(
        &self,
        live: &[i64],
        probe: impl FnMut(i64) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        sorted_subset_with_dirty(live, &self.members, &self.changed, probe)
    }

    /// The set that an earlier statement read, unless too much has changed since.
    pub(crate) fn recall(
        probe: &CSiftScopeUnionProbe,
        scope_ix: &sift_abi::HostRel,
        snapshot: Option<&HostSnap>,
        memory: McxtRef<'_>,
    ) -> Result<Option<Self>, SiftError> {
        let snapshot = snapshot.map_or(core::ptr::null_mut(), HostSnap::as_ptr);
        let Some(memo) = find_memo(probe) else {
            return Ok(None);
        };
        let scratch = PgMemCtx::growing(memory, c"sift scope union member changes")?;
        scratch.mcxt().switch(|| {
            let mut changed: CSiftConnKeys = FromZeros::new_zeroed();
            let raw = memo.as_ptr();
            // SAFETY: the backend owns this memo and the scratch context owns the changed keys.
            let status = unsafe {
                (*raw).used = cachebudget_evict_sift_cache_tick();
                pg_try_call(|| {
                    sift_scope_changed(
                        scope_ix.as_ptr().cast(),
                        probe.scope_ord,
                        (&raw const (*raw).stamp).cast(),
                        snapshot.cast(),
                        64,
                        &probe.target_key,
                        1,
                        core::ptr::null_mut(),
                        (&raw mut changed).cast(),
                    )
                })?
            };
            // SAFETY: a filled memo keeps `n` members, and the changed keys lie in the scratch memory.
            Ok((status == 0).then(|| unsafe {
                let memo = memo.as_ref();
                Self {
                    members: crate::guard::opt_slice(memo.members, memo.n as usize).to_vec(),
                    changed: crate::guard::opt_slice(changed.keys, changed.n as usize).to_vec(),
                }
            }))
        })
    }

    /// Reads the set, and keeps it for later statements when no row of an open transaction is in it.
    pub(crate) fn load(
        probe: &CSiftScopeUnionProbe,
        scope_ix: &sift_abi::HostRel,
        snapshot: Option<&HostSnap>,
        memory: McxtRef<'_>,
    ) -> Result<Self, SiftError> {
        let snapshot = snapshot.map_or(core::ptr::null_mut(), HostSnap::as_ptr);
        let scratch = PgMemCtx::growing(memory, c"sift scope union member read")?;
        scratch.mcxt().switch(|| {
            let heap = OpenRel::<sift_abi::HostRel>::open(
                summary::scope_fact_oid(unsafe { PgRef::from_raw(scope_ix.as_ptr().cast()) })? as u32,
                PG_LOCK_ACCESS_SHARE,
            )?;
            let heap = heap.as_ptr().cast::<PgNode>();
            let key_name = summary::spec_key_name(scope_ix, probe.scope_ord as u64)?.as_ptr().cast::<PgNode>();
            let mut stamp = [CSiftConnStamp::default(); SIFT_SCOPE_JOURNALS];
            let wrote = (cat::tail::catalog_state()?.3 >> 33) & 1 != 0;
            // SAFETY: the relation and snapshot are live during both reads.
            let keep = !wrote
                && unsafe {
                    pg_try_call(|| {
                        sift_scope_take(scope_ix.as_ptr().cast(), probe.scope_ord, snapshot.cast(), stamp.as_mut_ptr())
                    })?
                } == 0;
            let mut count = 0;
            // SAFETY: PostgreSQL returns count members in the scratch context.
            let members = unsafe {
                let values = pg_try_call(|| {
                    sift_scope_members(
                        heap.cast(),
                        scope_ix.as_ptr().cast(),
                        key_name.cast(),
                        core::ptr::null_mut(),
                        snapshot.cast(),
                        &probe.target_key,
                        1,
                        &mut count,
                    )
                })?;
                crate::guard::opt_slice(values, count as usize).to_vec()
            };
            if keep {
                remember(probe, &members, stamp)?;
            }
            Ok(Self { members, changed: Vec::new() })
        })
    }
}

unsafe extern "C" {
    fn sift_ap_union_memo_slot(slot: c_int) -> *mut CUnionMemberMemo;
    fn sift_ap_union_memo_publish(
        memo: *mut CUnionMemberMemo,
        published: &mut *mut CUnionMemberMemo,
        memory: &mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

fn find_memo(probe: &CSiftScopeUnionProbe) -> Option<NonNull<CUnionMemberMemo>> {
    for slot in 0..UNION_MEMBER_SLOTS {
        // SAFETY: C keeps `UNION_MEMBER_SLOTS` memos.
        let memo = NonNull::new(unsafe { sift_ap_union_memo_slot(slot as c_int) });
        // SAFETY: the slots are static, and only this backend changes them.
        if memo.is_some_and(|memo| unsafe {
            let memo = memo.as_ref();
            !memo.cx.is_null()
                && (memo.index, memo.ord, memo.key) == (probe.scope_ix, probe.scope_ord, probe.target_key)
                && same_legs(&memo.legs, &probe.legs)
        }) {
            return memo;
        }
    }
    None
}

fn remember(
    probe: &CSiftScopeUnionProbe,
    members: &[i64],
    stamp: [CSiftConnStamp; SIFT_SCOPE_JOURNALS],
) -> Result<(), SiftError> {
    let slot = find_memo(probe).map_or(core::ptr::null_mut(), NonNull::as_ptr);
    let (mut memo, mut memory) = (core::ptr::null_mut::<CUnionMemberMemo>(), core::ptr::null_mut::<HostMemCtx>());
    // SAFETY: `slot` is null or a static slot that the publish empties.
    unsafe { host_result!(sift_ap_union_memo_publish(slot, &mut memo, &mut memory)) }?;
    // SAFETY: the memo is null or a static slot that was just emptied, and its memory lives until it is emptied again.
    unsafe {
        let Some(memo) = memo.as_mut() else {
            return Ok(());
        };
        let kept: &mut [i64] = <McxtRef<'_>>::from_raw(memory).alloc_slice(members)?;
        (memo.index, memo.ord, memo.key) = (probe.scope_ix, probe.scope_ord, probe.target_key);
        (memo.legs, memo.stamp) = (probe.legs, stamp);
        (memo.members, memo.n) = (kept.as_mut_ptr(), kept.len() as u32);
    }
    Ok(())
}
