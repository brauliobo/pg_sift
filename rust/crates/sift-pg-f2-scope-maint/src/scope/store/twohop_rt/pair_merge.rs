use super::super::impact_members::{CSiftF2MemberRead, sift_f2s_selected_key, sift_rs_f2b_member_add};
use super::super::route_reader::sift_rs_f2b_i64_in_sorted;
use super::*;
use crate::f2::cube::abi::{SiftScopeMemberSpanC, SiftScopePairMapC};
use crate::f2::cube::pairmap::{
    sift_rs_f2a_spm_free, sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_member_at, sift_rs_f2a_spm_ordinal_at,
};
use crate::scope::store::Phase;
use crate::scope::store::pg::probe::key_index::leading_column;
/// Adds the members of the keys of `r`, in the order of the members.
///
/// # Safety
/// The declaration is one of the index, the read is set up, and the snapshot and the key map are live.
pub(crate) unsafe fn read_members(
    r: &mut CSiftF2MemberRead,
    heap: &HostRel,
    index: &HostRel,
    spec: *const CScopeKeyDecl,
    snap: *mut HostSnap,
    key_map: *mut CSiftKeyMap,
) -> Result<(), SiftError> {
    Phase::ReadMembers.visit();
    // SAFETY: the caller answers for all of them. The spools use the tracker alone.
    let (reader, memory, keys) = unsafe {
        let reader = PairReader::new(heap, index, &*spec, &*snap, r.map, key_map);
        (reader, SpoolMemory::from_raw((&raw mut r.mem).cast()), opt_slice(r.keys, r.nkeys as usize))
    };
    let direct = reader.direct()?;
    let (member, key) = (reader.member_column(&direct.rel, direct.a)?, reader.key_column(&direct.rel, direct.b)?);
    let mut pairs = None;
    let selection = *r;
    // SAFETY: the keys of the read do not change.
    let wanted = |key| unsafe { sift_f2s_selected_key(&selection, key) }.is_some();
    if let Some(by_key) = key_index(&direct.rel, direct.btree, direct.b, direct.a)? {
        let found = pairs.insert(memory.spool(Spooled::Pairs)?);
        let mut found = PairSink { spool: found, filter: None, key_first: false };
        reader.probe(&direct.rel, &by_key, member, key)?.put_each(keys, &mut found)?;
    } else {
        let btree = direct.index()?;
        let ordered = leading_column(&btree) == Some((direct.a, false));
        if ordered && !reader.is_joined() && !reader.members.is_some() {
            let mut scan = reader.scan(&direct.rel, &btree, member, key)?;
            let mut rows = scan.seek([])?;
            while let Some(row) = rows.next()? {
                // SAFETY: the read is set up.
                if !unsafe { add_member(r, row.b()?, || row.a()) }? {
                    break;
                }
            }
            note_visits(scan.visits());
        } else {
            let found = pairs.insert(memory.spool(Spooled::Pairs)?);
            reader.put_all(&direct, member, key, Some(&wanted), found)?;
        }
    }
    let Some(mut pairs) = pairs else {
        return Ok(());
    };
    if reader.is_joined() && !reader.probe_hops(keys, memory, &mut pairs)? {
        reader.put_hops(memory, Some(&wanted), &mut pairs)?;
    }
    pairs.sort()?;
    while let Some((member, key)) = pairs.next_pair()? {
        sift_pg_base::pg::error::check_interrupts()?;
        // SAFETY: the read is set up.
        if !unsafe { add_member(r, key, || Ok(member)) }? {
            break;
        }
    }
    Ok(())
}
/// Adds the member of a pair if the read wants its key, `false` when the read has all that it may hold.
///
/// # Safety
/// The read is set up.
unsafe fn add_member(
    r: &mut CSiftF2MemberRead,
    key: i64,
    member: impl FnOnce() -> Result<i64, SiftError>,
) -> Result<bool, SiftError> {
    // SAFETY: the caller answers for the read.
    unsafe {
        match sift_f2s_selected_key(r, key) {
            Some(key) => sift_rs_f2b_member_add(r, member()?, key),
            None => Ok(true),
        }
    }
}
/// The entry of C for [`read_members`].
///
/// # Safety
/// As for [`read_members`], for all of the pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_read_members(
    r: *mut CSiftF2MemberRead,
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CScopeKeyDecl,
    snap: *mut HostSnap,
    key_map: *mut CSiftKeyMap,
) {
    // SAFETY: the caller answers for them.
    unsafe { crate::pg_result(index, || read_members(&mut *r, &*heap, &*index, spec, snap, key_map)) };
}
/// The pairs of `base` without the changed members, and those of `edits`. Frees `base`.
///
/// # Safety
/// Both are maps of one summary, and nothing uses `base` after this.
pub(crate) unsafe fn sift_f2s_merge_pairs(
    base: *mut SiftScopePairMapC,
    edits: &SiftScopePairMapC,
    changed: &[i64],
    multiset: bool,
) -> Result<*mut SiftScopePairMapC, SiftError> {
    Phase::MergePairs.visit();
    let memory = PairMemory::new(c"scope pairs", 4)?;
    let mut pairs = memory.lent().spool(Spooled::PairsAndKeys)?;
    // SAFETY: the caller answers for the maps.
    unsafe {
        for (map, replaced) in [(&*base, changed), (edits, &[][..])] {
            for i in 0..map.nmembers {
                let mut span = SiftScopeMemberSpanC::default();
                sift_pg_base::pg::check_interrupts()?;
                sift_rs_f2a_spm_member_at(map, i, &mut span)?;
                if sift_rs_f2b_i64_in_sorted(replaced, span.id) {
                    continue;
                }
                for at in span.first..span.end {
                    let (mut ordinal, mut key) = (0u32, 0i64);
                    sift_rs_f2a_spm_ordinal_at(map, at, &mut ordinal)?;
                    sift_rs_f2a_spm_key_of(map, ordinal, &mut key)?;
                    pairs.put(span.id, key)?;
                }
            }
        }
        sift_rs_f2a_spm_free(base)?;
    }
    pair_map(c"scope pair merge map", &memory, pairs, multiset)
}
