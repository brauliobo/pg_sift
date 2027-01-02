//! The pairs of the changed members, read again from the relation of the scope key.
use super::PairRel;
use super::key_index::leading_column;
use super::pair_scan::{KeyMapRef, PairColumn, PairScan, Side};
use crate::f2::cube::abi::{SiftScopeMemberKeyC, SiftScopePairMapC};
use crate::scope::store::mem_replace::sift_f2s_mem_map;
use crate::scope::store::pg::pg_try_copy;
use crate::scope::store::structs::CScopeParts;
use sift_host::SiftError;

/// The pair map `old` with the pairs of the changed members as they are now, for the keys of the read.
///
/// # Safety
/// The parts are open, and `old` is the pair map of their summary.
pub(crate) fn reread_changed(
    p: &CScopeParts,
    old: Option<&SiftScopePairMapC>,
) -> Result<*mut SiftScopePairMapC, SiftError> {
    let old = old.map_or(core::ptr::null(), core::ptr::from_ref);
    // SAFETY: the parts keep their relations, their configuration, the snapshot and the lists.
    let (heap, owner, sc, snap, changed, wanted) = unsafe {
        let sc = p.cfg();
        let owner = p.owner();
        let changed = &*p.pair_changed;
        (&*p.heap, owner, sc, &*p.snap, changed, &*p.keys)
    };
    // SAFETY: as above, for the key maps and the declaration.
    let (pairs, members, keys) = unsafe {
        let members = KeyMapRef::from_raw(sift_f2s_mem_map(
            sc.mem.cast::<crate::scope::store::mem_replace::CSiftF2Mem>().as_ref(),
        ));
        (PairRel::open(heap, owner, sc.spec, 0)?, members, KeyMapRef::from_raw(p.km))
    };
    let index = pairs.index()?;
    let (member, key) = (PairColumn::new(&pairs.rel, pairs.a, members)?, PairColumn::new(&pairs.rel, pairs.b, keys)?);
    let mut now = Vec::new();
    if leading_column(&index).is_some_and(|(column, _)| column == pairs.a) {
        let mut scan = PairScan::open(&pairs.rel, &index, snap, member, key, [Side::A])?;
        for &member in changed {
            let mut rows = scan.seek([member])?;
            while let Some(row) = rows.next()? {
                let key = row.b()?;
                if wanted.binary_search(&key).is_ok() {
                    now.push(SiftScopeMemberKeyC { member, key });
                }
            }
        }
    } else {
        let mut scan = PairScan::open(&pairs.rel, &index, snap, member, key, [Side::A, Side::B])?;
        for &member in changed {
            sift_pg_base::pg::error::check_interrupts()?;
            for &key in wanted {
                if scan.seek([member, key])?.next()?.is_some() {
                    now.push(SiftScopeMemberKeyC { member, key });
                }
            }
        }
    }
    sift_host::sort::sort_unstable_by_key(&mut now[..], |pair| (pair.member, pair.key));
    now.dedup_by_key(|pair| (pair.member, pair.key));
    let (members, count) = (changed.as_ptr(), changed.len() as u32);
    let (pairs, npairs) = (now.as_ptr(), now.len() as u32);
    // SAFETY: the lists are live, and the caller answers for the map.
    unsafe { pg_try_copy(|| crate::f2::cube::api_io::sift_spm_patched(&*old, members, count, pairs, npairs)) }
}
