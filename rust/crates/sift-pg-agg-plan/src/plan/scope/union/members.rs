//! The members of one scope key, read whole instead of asked for one by one.
use crate::plan::abi::scope::{CSiftScopeLeg, CSiftScopeUnionProbe};
use crate::plan::host::scope::summary;
use crate::plan::join::lookup_found::CSiftConnKeys;
use crate::plan::scope::pg::{cat, exec};
use crate::plan::scope::pg_leaf::{PG_LOCK_ACCESS_SHARE, u2p};
use core::ptr::NonNull;
use sift_abi::ffi::CSiftConnStamp;
use sift_abi::{HostMemCtx, PgNode};
use sift_col_api::SIFT_SCOPE_JOURNALS;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};
use sift_pg_base::zero::FromZeros;
use sift_scope_plan::union_probe::{Membership, member_lookup, sorted_subset_with_dirty};

const MEMO_SLOTS: u64 = 8;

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
        scope_ix: *mut PgNode,
        snapshot: *mut PgNode,
        memory: McxtRef<'_>,
    ) -> Result<Option<Self>, SiftError> {
        let Some(memo) = find_memo(probe)? else {
            return Ok(None);
        };
        let scratch = PgMemCtx::growing(memory, c"sift scope union member changes")?;
        scratch.mcxt().switch(|| {
            let mut changed: CSiftConnKeys = FromZeros::new_zeroed();
            let usable = exec::union_memo_changed(
                memo.as_ptr().cast(),
                scope_ix as usize as u64,
                probe.scope_ord as u64,
                snapshot,
                (&raw const probe.target_key) as *mut PgNode,
                (&raw mut changed).cast(),
            )?;
            // SAFETY: a filled memo keeps `n` members, and the changed keys lie in the scratch memory.
            Ok((usable != 0).then(|| unsafe {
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
        scope_ix: *mut PgNode,
        snapshot: *mut PgNode,
        memory: McxtRef<'_>,
    ) -> Result<Self, SiftError> {
        let scratch = PgMemCtx::growing(memory, c"sift scope union member read")?;
        scratch.mcxt().switch(|| {
            let (ord, snapshot) = (probe.scope_ord as u64, snapshot as usize as u64);
            let heap = cat::table_open(summary::scope_fact_oid(scope_ix)?)?;
            let key_name = summary::spec_key_name(scope_ix, ord)?;
            let mut stamp = [CSiftConnStamp::default(); SIFT_SCOPE_JOURNALS];
            let wrote = (cat::tail::catalog_state()?.3 >> 33) & 1 != 0;
            let keep = !wrote && exec::release_union_memo(scope_ix, ord, snapshot, stamp.as_mut_ptr().cast())? != 0;
            let key = (&raw const probe.target_key) as *mut PgNode;
            let (values, count) = exec::publish_union_memo(heap, scope_ix as usize as u64, key_name, snapshot, key)?;
            // SAFETY: the read left `count` members in the scratch memory.
            let members = unsafe { crate::guard::opt_slice(u2p::<i64>(values), count as u32 as usize) }.to_vec();
            if keep {
                remember(probe, &members, stamp)?;
            }
            cat::table_close(heap, PG_LOCK_ACCESS_SHARE)?;
            Ok(Self { members, changed: Vec::new() })
        })
    }
}

fn find_memo(probe: &CSiftScopeUnionProbe) -> Result<Option<NonNull<CUnionMemberMemo>>, SiftError> {
    for slot in 0..MEMO_SLOTS {
        let memo = NonNull::new(exec::union_member_memo(crate::pg::node_ptr(slot))?.cast::<CUnionMemberMemo>());
        // SAFETY: the slots are static, and only this backend changes them.
        if memo.is_some_and(|memo| unsafe {
            let memo = memo.as_ref();
            !memo.cx.is_null()
                && (memo.index, memo.ord, memo.key) == (probe.scope_ix, probe.scope_ord, probe.target_key)
                && same_legs(&memo.legs, &probe.legs)
        }) {
            return Ok(memo);
        }
    }
    Ok(None)
}

fn remember(
    probe: &CSiftScopeUnionProbe,
    members: &[i64],
    stamp: [CSiftConnStamp; SIFT_SCOPE_JOURNALS],
) -> Result<(), SiftError> {
    let slot = find_memo(probe)?.map_or(core::ptr::null_mut(), |memo| memo.as_ptr().cast());
    let (memo, memory) = exec::open_union_memo(slot)?;
    // SAFETY: the memo is null or a static slot that was just emptied, and its memory lives until it is emptied again.
    unsafe {
        let Some(memo) = memo.cast::<CUnionMemberMemo>().as_mut() else {
            return Ok(());
        };
        let kept: &mut [i64] = <McxtRef<'_>>::from_raw(memory.cast()).alloc_slice(members)?;
        (memo.index, memo.ord, memo.key) = (probe.scope_ix, probe.scope_ord, probe.target_key);
        (memo.legs, memo.stamp) = (probe.legs, stamp);
        (memo.members, memo.n) = (kept.as_mut_ptr(), kept.len() as u32);
    }
    Ok(())
}
