use super::super::impact_members::{CSiftF2MemberRead, sift_f2s_selected_key, sift_rs_f2b_member_add};
use super::super::route_reader::sift_rs_f2b_i64_in_sorted;
use super::*;
use crate::abi::consts::SIFT_BUDGET_WORK_MEM;
use crate::c::sift_host_mem_budget_bytes;
use crate::f2::cube::abi::{SiftScopeMemberSpanC, SiftScopePairMapC};
use crate::f2::cube::pairmap::{
    sift_rs_f2a_spm_free, sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_member_at, sift_rs_f2a_spm_ordinal_at,
};
use crate::scope::store::Phase;
use crate::scope::store::open::KeyCodes;
use crate::scope::store::pg::probe::declared_scope;
use crate::scope::store::pg::probe::key_index::leading_column;
use crate::shared::SIFT_MEM_GEN_BLOCK;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};
/// Gives `add` each member of the wanted keys with the place of its key, in the order of the members, until it is `false`.
fn each_member(
    reader: PairReader<'_>,
    memory: SpoolMemory<'_>,
    keys: &[i64],
    place: &dyn Fn(i64) -> Option<u32>,
    mut add: impl FnMut(i64, u32) -> Result<bool, SiftError>,
) -> Result<(), SiftError> {
    Phase::ReadMembers.visit();
    let direct = reader.direct()?;
    let (member, key) = (reader.member_column(&direct.rel, direct.a)?, reader.key_column(&direct.rel, direct.b)?);
    let wanted = |key| place(key).is_some();
    let mut pairs = if let Some(by_key) = key_index(&direct.rel, direct.btree, direct.b, direct.a)? {
        let mut pairs = memory.spool(Spooled::Pairs)?;
        let mut found = PairSink { spool: &mut pairs, filter: None, key_first: false };
        reader.probe(&direct.rel, &by_key, member, key)?.put_each(keys, &mut found)?;
        pairs
    } else {
        let btree = direct.index()?;
        let ordered = leading_column(&btree) == Some((direct.a, false));
        if ordered && !reader.is_joined() && !reader.members.is_some() {
            let mut scan = reader.scan(&direct.rel, &btree, member, key)?;
            let mut rows = scan.seek([])?;
            while let Some(row) = rows.next()? {
                if let Some(place) = place(row.b()?)
                    && !add(row.a()?, place)?
                {
                    break;
                }
            }
            note_visits(scan.visits());
            return Ok(());
        }
        let mut pairs = memory.spool(Spooled::Pairs)?;
        reader.put_all(&direct, member, key, Some(&wanted), &mut pairs)?;
        pairs
    };
    if reader.is_joined() && !reader.probe_hops(keys, memory, &mut pairs)? {
        reader.put_hops(memory, Some(&wanted), &mut pairs)?;
    }
    pairs.sort()?;
    while let Some((member, key)) = pairs.next_pair()? {
        sift_pg_base::pg::error::check_interrupts()?;
        if let Some(place) = place(key)
            && !add(member, place)?
        {
            break;
        }
    }
    Ok(())
}
/// Adds the members of the keys of `r`, in the order of the members.
///
/// # Safety
/// The declaration is one of the index, the read is set up, and the snapshot and the key map are live.
pub(crate) fn read_members(
    r: &mut CSiftF2MemberRead,
    heap: &HostRel,
    index: &HostRel,
    spec: &CScopeKeyDecl,
    snap: &HostSnap,
    key_map: Option<&mut CSiftKeyMap>,
) -> Result<(), SiftError> {
    let key_map = key_map.map_or(ptr::null_mut(), ptr::from_mut);
    // SAFETY: the caller answers for all of them. The spools use the tracker alone, and the keys do not change.
    unsafe {
        let reader = PairReader::new(heap, index, spec, snap, r.map, key_map);
        let (memory, keys) = (SpoolMemory(&*(&raw mut r.mem).cast()), opt_slice(r.keys, r.nkeys as usize));
        let selection = *r;
        let place = |key| sift_f2s_selected_key(&selection, key);
        each_member(reader, memory, keys, &place, |member, place| sift_rs_f2b_member_add(r, member, place))
    }
}
crate::scope::store::pg::pg_safe_fns! {
/// The members that `key` has for the snapshot, sorted, none when they need more than their share of `work_mem`.
    pub live_members(
    heap: &HostRel,
    index: &HostRel,
    ord: i32,
    snap: &HostSnap,
    codes: Option<KeyCodes<'_>>,
    key: i64,
) -> Result<Option<Vec<i64>>, SiftError> => {
        let Some(spec) = declared_scope(index, ord)? else { return Ok(None) };
        // SAFETY: a read of the settings, and the current context outlives this call.
        let (share, current) = {
            (
                (sift_host_mem_budget_bytes(SIFT_BUDGET_WORK_MEM as u8, 1, 1) / 4).max(SIFT_MEM_GEN_BLOCK),
                McxtRef::from_raw(ptr::null_mut()),
            )
        };
        let limit = share / (size_of::<i64>() + size_of::<u32>());
        let scratch = PgMemCtx::growing(current, c"sift scope cover members")?;
        let (mut members, mut fits) = (Vec::new(), true);
        scratch.mcxt().switch(|| {
            let memory = PairMemory::within(c"agg_scope_dedup", scratch.mcxt(), share)?;
            // SAFETY: the declaration is one of the index, and nothing else reads the codes during this call.
            let reader = { PairReader::new(heap, index, spec, snap, ptr::null_mut(), KeyCodes::as_ptr(codes)) };
            each_member(reader, memory.lent(), &[key], &|found| (found == key).then_some(0), |member, _| {
                if members.last() != Some(&member) {
                    fits = members.len() < limit;
                    if fits {
                        members.push(member);
                    }
                }
                Ok(fits)
            })
        })?;
        Ok(fits.then_some(members))
    };
}
/// The pairs of `base` without the changed members, and those of `edits`. Frees `base`.
///
/// # Safety
/// Both are maps of one summary, and nothing uses `base` after this.
pub(crate) fn sift_f2s_merge_pairs(
    base: Option<&mut SiftScopePairMapC>,
    edits: &SiftScopePairMapC,
    changed: &[i64],
    multiset: bool,
) -> Result<*mut SiftScopePairMapC, SiftError> {
    Phase::MergePairs.visit();
    let Some(base) = base else {
        return Ok(core::ptr::null_mut());
    };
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
