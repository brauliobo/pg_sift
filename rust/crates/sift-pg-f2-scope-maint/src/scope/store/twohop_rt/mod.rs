//! The pairs of members and keys of a scope key, read from its relations.
use super::mem_replace::sift_f2s_mem_map;
use super::pair_pages_rt::pair_pages;
#[cfg(feature = "testing")]
use super::pg_leaf::debug1_str;
use super::slot_abi::sift_pg_w5a_mcxt_alloc_huge;
use super::spool::{PairMemory, ScopeSpool, SpoolMemory, Spooled, join_via, settle_codes};
use super::structs::CScopeParts;
use super::v3_rt::sift_pg_pairs_multiset;
use crate::f2::cube::abi::SiftScopePairMapC;
use crate::f2::cube::pairmap::sift_spm_build;
use crate::scope::store::cfg::structs::{CScopeCfgFull, CScopeKeyDecl};
use crate::scope::store::pg::pg_try_copy;
use crate::scope::store::pg::probe::PairRel;
use crate::scope::store::pg::probe::journal::Journal;
use crate::scope::store::pg::probe::key_index::key_index;
use crate::scope::store::pg::probe::key_probe::{KeyProbe, PairSink};
use crate::scope::store::pg::probe::pair_scan::{KeyMapRef, PairColumn, PairScan};
use core::ffi::{CStr, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_OID;
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::guard::opt_slice;
use sift_pg_col::scope::make::{sift_rs_scope_hop_journal, sift_rs_scope_journal_index};
#[cfg(feature = "testing")]
use sift_pg_sys::pg::GetMemoryChunkSpace;
mod pair_merge;
pub use self::pair_merge::live_members;
pub(crate) use self::pair_merge::{read_members, sift_f2s_merge_pairs};
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct CConnKeysFull {
    pub keys: *mut i64,
    pub kept: *mut u8,
    pub _pad0: u64,
    pub n: u32,
    pub _tail: [u8; 12],
}
const _: () = assert!(size_of::<CConnKeysFull>() == 40);
pub(crate) fn sift_f2s_pairs_array(n: u64, width: usize) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        crate::pg_try_fn(core::ptr::null_mut(), || sift_pg_w5a_mcxt_alloc_huge((n.max(1) as usize) * width, &mut out))
    };
    out
}
#[cfg(feature = "testing")]
unsafe fn map_bytes(pm: *mut SiftScopePairMapC) -> usize {
    use super::pg_leaf::sift_pg_mcxt_allocated;
    use crate::cube::abi::SiftScopePairProbeC;
    use crate::scope::store::delta::rt::sift_pg_mcxt_of;
    unsafe {
        let map = &*pm;
        let held = if map.probe.is_null() {
            GetMemoryChunkSpace(map.member_ids.cast())
                + GetMemoryChunkSpace(map.scope_keys.cast())
                + GetMemoryChunkSpace(map.offsets.cast())
                + GetMemoryChunkSpace(map.key_ordinals.cast())
        } else {
            let probe = &*map.probe.cast::<SiftScopePairProbeC>();
            sift_pg_mcxt_allocated(sift_pg_mcxt_of(probe.arg.cast())) as usize
        };
        held + GetMemoryChunkSpace(pm.cast())
    }
}
/// The map of the pairs in a spool.
pub(super) fn pair_map(
    _name: &'static CStr,
    _memory: &PairMemory,
    mut pairs: ScopeSpool<'_>,
    multiset: bool,
) -> Result<*mut SiftScopePairMapC, SiftError> {
    let map = if pairs.spilled() {
        pairs.sort()?;
        pair_pages(&mut pairs, multiset)?
    } else {
        let rows = pairs.rows_mut();
        let (rows, n) = (rows.as_mut_ptr(), rows.len() as u64);
        // SAFETY: the rows are the spool's, which nothing else reads.
        unsafe { pg_try_copy(|| sift_spm_build(rows.cast(), n, multiset)) }?
    };
    drop(pairs);
    #[cfg(feature = "testing")]
    // SAFETY: the map is new.
    crate::scope::common::note_memory(_name, _memory.budget(), unsafe { map_bytes(map) });
    Ok(map)
}
/// Whether the read of the pairs wants a key, by its code.
pub(super) type Wanted<'w> = &'w dyn Fn(i64) -> bool;

/// Reads the pairs of one scope key as a snapshot sees them.
#[derive(Copy, Clone)]
pub(super) struct PairReader<'a> {
    heap: &'a HostRel,
    index: &'a HostRel,
    spec: &'a CScopeKeyDecl,
    snap: &'a HostSnap,
    members: KeyMapRef<'a>,
    keys: KeyMapRef<'a>,
}
impl<'a> PairReader<'a> {
    /// # Safety
    /// The declaration is one of the index. The maps, null for columns of integers, are open for `'a`, and nothing
    /// else borrows them.
    pub(super) unsafe fn new(
        heap: &'a HostRel,
        index: &'a HostRel,
        spec: &'a CScopeKeyDecl,
        snap: &'a HostSnap,
        members: *mut CSiftKeyMap,
        keys: *mut CSiftKeyMap,
    ) -> Self {
        // SAFETY: the caller answers for the maps.
        let (members, keys) = unsafe { (KeyMapRef::from_raw(members), KeyMapRef::from_raw(keys)) };
        Self { heap, index, spec, snap, members, keys }
    }
    pub(super) fn is_joined(&self) -> bool {
        !self.spec.joined.is_null()
    }
    fn is_multiset(&self) -> Result<bool, SiftError> {
        let (index, spec) = (self.index.as_ptr(), ptr::from_ref(self.spec));
        // SAFETY: the declaration is one of the index.
        unsafe { pg_try_copy(|| sift_pg_pairs_multiset(index.cast(), spec.cast())) }
    }
    fn relation(&self, hop: i32) -> Result<PairRel, SiftError> {
        // SAFETY: the declaration is one of the index.
        unsafe { PairRel::open(self.heap, self.index, self.spec, hop) }
    }
    /// The member and the key of a pair.
    pub(super) fn direct(&self) -> Result<PairRel, SiftError> {
        self.relation(0)
    }
    /// The group and the key of a pair of the joined relation.
    fn joined(&self) -> Result<PairRel, SiftError> {
        self.relation(1)
    }
    /// The group and the member of a pair of the relation in between.
    fn via(&self) -> Result<PairRel, SiftError> {
        self.relation(2)
    }
    pub(super) fn member_column(&self, rel: &HostRel, attnum: i16) -> Result<PairColumn<'a>, SiftError> {
        PairColumn::new(rel, attnum, self.members)
    }
    pub(super) fn key_column(&self, rel: &HostRel, attnum: i16) -> Result<PairColumn<'a>, SiftError> {
        PairColumn::new(rel, attnum, self.keys)
    }
    /// A probe of `rel` through `index` that finds the codes of one column by the keys in another.
    pub(super) fn probe<'r>(
        &self,
        rel: &'r HostRel,
        index: &'r HostRel,
        code: PairColumn<'r>,
        key: PairColumn<'r>,
    ) -> Result<KeyProbe<'r>, SiftError>
    where
        'a: 'r,
    {
        KeyProbe::open(rel, index, self.snap, code, key)
    }
    pub(super) fn scan<'r>(
        &self,
        rel: &'r HostRel,
        index: &'r HostRel,
        a: PairColumn<'r>,
        b: PairColumn<'r>,
    ) -> Result<PairScan<'r, 0>, SiftError>
    where
        'a: 'r,
    {
        PairScan::open(rel, index, self.snap, a, b, [])
    }
    /// Puts all pairs of a relation into `out`, or those with a wanted key.
    pub(super) fn put_all<'r>(
        &self,
        pairs: &'r PairRel,
        a: PairColumn<'r>,
        b: PairColumn<'r>,
        wanted: Option<Wanted<'_>>,
        out: &mut ScopeSpool<'_>,
    ) -> Result<(), SiftError>
    where
        'a: 'r,
    {
        let index = pairs.index()?;
        let mut scan = PairScan::open(&pairs.rel, &index, self.snap, a, b, [])?;
        let mut rows = scan.seek([])?;
        while let Some(row) = rows.next()? {
            let b = row.b()?;
            if wanted.is_none_or(|wanted| wanted(b)) {
                out.put(row.a()?, b)?;
            }
        }
        note_visits(scan.visits());
        Ok(())
    }
    /// Puts the pairs that come through a group into `out`, from all rows of both relations.
    pub(super) fn put_hops<'m>(
        &self,
        memory: SpoolMemory<'m>,
        wanted: Option<Wanted<'_>>,
        out: &mut ScopeSpool<'m>,
    ) -> Result<(), SiftError> {
        let (mut groups, mut hop) = (memory.spool(Spooled::Pairs)?, memory.spool(Spooled::Pairs)?);
        let (joined, via) = (self.joined()?, self.via()?);
        let group = PairColumn::new(&joined.rel, joined.a, KeyMapRef::NONE)?;
        self.put_all(&joined, group, self.key_column(&joined.rel, joined.b)?, wanted, &mut groups)?;
        let group = PairColumn::new(&via.rel, via.a, KeyMapRef::NONE)?;
        self.put_all(&via, group, self.member_column(&via.rel, via.b)?, None, &mut hop)?;
        join_via(&mut groups, &mut hop, out)
    }
    /// Puts the pairs of the keys that come through a group into `out`, `false` when no index finds them.
    pub(super) fn probe_hops(
        &self,
        keys: &[i64],
        memory: SpoolMemory<'_>,
        out: &mut ScopeSpool<'_>,
    ) -> Result<bool, SiftError> {
        let (joined, via) = (self.joined()?, self.via()?);
        let by_key = key_index(&joined.rel, joined.btree, joined.b, joined.a)?;
        let by_group = key_index(&via.rel, via.btree, via.a, via.b)?;
        let (Some(by_key), Some(by_group)) = (by_key, by_group) else {
            return Ok(false);
        };
        let mut groups = memory.spool(Spooled::Pairs)?;
        let group = PairColumn::new(&joined.rel, joined.a, KeyMapRef::NONE)?;
        self.probe(&joined.rel, &by_key, group, self.key_column(&joined.rel, joined.b)?)?
            .put_each(keys, &mut PairSink { spool: &mut groups, filter: None, key_first: false })?;
        let group = PairColumn::new(&via.rel, via.a, KeyMapRef::NONE)?;
        self.probe(&via.rel, &by_group, self.member_column(&via.rel, via.b)?, group)?
            .put_via(&mut groups, &mut PairSink { spool: out, filter: None, key_first: false })?;
        Ok(true)
    }
    /// The journal of a relation: 0 for the pairs, and the number of a hop for the others. 0 when it has none.
    fn journal<'r>(&self, pairs: &'r PairRel, hop: i32) -> Result<Option<Journal<'r>>, SiftError> {
        let (rel, a, b, btree) = (&*pairs.rel, pairs.a, pairs.b, pairs.btree);
        let mut oid = INVALID_OID;
        // SAFETY: the relation is open.
        unsafe {
            if self.is_joined() {
                oid = sift_rs_scope_hop_journal(rel, hop, a, b, btree)?;
            } else {
                sift_rs_scope_journal_index(rel, a, b, btree, &raw mut oid)?;
            }
        }
        Ok((oid != INVALID_OID).then_some(Journal { rel, oid, btree }))
    }
    /// Puts the pairs of the changed members into `out`. Returns the rows it read, `None` when no index finds them.
    fn put_changed(
        &self,
        changed: &[i64],
        wanted: Option<&[i64]>,
        out: &mut ScopeSpool<'_>,
    ) -> Result<Option<u64>, SiftError> {
        let pairs = self.direct()?;
        let (rel, member, key) = (&*pairs.rel, pairs.a, pairs.b);
        if let Some(index) = key_index(rel, pairs.btree, member, key)? {
            let mut probe = self.probe(rel, &index, self.key_column(rel, key)?, self.member_column(rel, member)?)?;
            probe.put_any(changed, &mut PairSink { spool: out, filter: wanted, key_first: true })?;
            return Ok(Some(probe.visits()));
        }
        if let Some(wanted) = wanted
            && let Some(index) = key_index(rel, pairs.btree, key, member)?
        {
            let mut probe = self.probe(rel, &index, self.member_column(rel, member)?, self.key_column(rel, key)?)?;
            probe.put_each(wanted, &mut PairSink { spool: out, filter: Some(changed), key_first: false })?;
            return Ok(Some(probe.visits()));
        }
        let Some(journal) = self.journal(&pairs, 0)? else {
            return Ok(None);
        };
        let (member, key) = (self.member_column(rel, member)?, self.key_column(rel, key)?);
        let mut out = PairSink { spool: out, filter: wanted, key_first: true };
        journal.put_pairs(self.snap, &key, &member, &member, changed, &mut out).map(Some)
    }
    /// As [`Self::put_changed`], for the pairs that come through a group.
    fn put_changed_hops<'m>(
        &self,
        changed: &[i64],
        wanted: Option<&[i64]>,
        memory: SpoolMemory<'m>,
        out: &mut ScopeSpool<'m>,
    ) -> Result<Option<u64>, SiftError> {
        let (joined, via) = (self.joined()?, self.via()?);
        let by_group = key_index(&joined.rel, joined.btree, joined.a, joined.b)?;
        let journal = if by_group.is_none() { self.journal(&joined, 1)? } else { None };
        if by_group.is_none() && journal.is_none() {
            return Ok(None);
        }
        let mut groups = memory.spool(Spooled::Pairs)?;
        let mut visits = {
            let rel = &*via.rel;
            let (group, member) = (PairColumn::new(rel, via.a, KeyMapRef::NONE)?, self.member_column(rel, via.b)?);
            let mut found = PairSink { spool: &mut groups, filter: None, key_first: false };
            if let Some(index) = key_index(rel, via.btree, via.b, via.a)? {
                let mut probe = self.probe(rel, &index, group, member)?;
                probe.put_any(changed, &mut found)?;
                probe.visits()
            } else if let Some(journal) = self.journal(&via, 2)? {
                journal.put_pairs(self.snap, &group, &member, &member, changed, &mut found)?
            } else {
                return Ok(None);
            }
        };
        let rel = &*joined.rel;
        let (group, key) = (PairColumn::new(rel, joined.a, KeyMapRef::NONE)?, self.key_column(rel, joined.b)?);
        if let Some(index) = &by_group {
            let mut probe = self.probe(rel, index, key, group)?;
            probe.put_via(&mut groups, &mut PairSink { spool: out, filter: wanted, key_first: true })?;
            visits += probe.visits();
        } else if let Some(journal) = &journal {
            let mut ids: Vec<i64> = Vec::new();
            groups.sort()?;
            while let Some((id, _)) = groups.next_pair()? {
                if ids.last() != Some(&id) {
                    ids.push(id);
                }
            }
            if !ids.is_empty() {
                let mut keys = memory.spool(Spooled::Pairs)?;
                let mut found = PairSink { spool: &mut keys, filter: wanted, key_first: true };
                visits += journal.put_pairs(self.snap, &key, &group, &group, &ids, &mut found)?;
                join_via(&mut keys, &mut groups, out)?;
            }
        }
        Ok(Some(visits))
    }
}
pub(super) fn note_visits(_visits: u64) {
    #[cfg(feature = "testing")]
    debug1_str(&format!("scope pair source: visits={_visits}"));
}
/// All pairs of a scope key. `intern` stores the values that have no code yet.
///
/// # Safety
/// The configuration is one of the index, its member map and `keys` are open or null, and the snapshot is live.
pub(crate) unsafe fn load_pairs(
    heap: &HostRel,
    index: &HostRel,
    sc: &CScopeCfgFull,
    snap: *mut HostSnap,
    keys: *mut CSiftKeyMap,
    intern: bool,
) -> Result<*mut SiftScopePairMapC, SiftError> {
    // SAFETY: the caller answers for all of them.
    let reader = unsafe { PairReader::new(heap, index, &*sc.spec, &*snap, sift_f2s_mem_map(sc.mem.cast()), keys) };
    let direct = reader.direct()?;
    // SAFETY: the declaration has a name.
    unsafe { direct.check_types(reader.spec.key_name) }?;
    let memory = PairMemory::new(c"scope pairs", if intern { 4 } else { 1 })?;
    let coded = intern && (reader.members.is_some() || reader.keys.is_some());
    let mut pairs = memory.lent().spool(if coded { Spooled::Pairs } else { Spooled::PairsAndKeys })?;
    if coded {
        reader.members.collect()?;
        reader.keys.collect()?;
    }
    let (member, key) = (reader.member_column(&direct.rel, direct.a)?, reader.key_column(&direct.rel, direct.b)?);
    reader.put_all(&direct, member, key, None, &mut pairs)?;
    if reader.is_joined() {
        reader.put_hops(memory.lent(), None, &mut pairs)?;
    }
    if coded {
        let (members, keys) = (reader.members.collected()?, reader.keys.collected()?);
        // SAFETY: the codes are those of the two maps of the pairs.
        pairs = unsafe { settle_codes(pairs, memory.lent(), &members, &keys) }?;
    }
    pair_map(c"scope pair map", &memory, pairs, reader.is_multiset()?)
}
/// The pairs of these keys, null when no index finds them.
///
/// # Safety
/// As for [`load_pairs`].
pub(crate) unsafe fn probe_pairs(
    heap: &HostRel,
    index: &HostRel,
    sc: &CScopeCfgFull,
    snap: *mut HostSnap,
    key_map: *mut CSiftKeyMap,
    keys: &[i64],
) -> Result<*mut SiftScopePairMapC, SiftError> {
    if keys.is_empty() {
        return Ok(ptr::null_mut());
    }
    // SAFETY: the caller answers for all of them.
    let reader = unsafe { PairReader::new(heap, index, &*sc.spec, &*snap, sift_f2s_mem_map(sc.mem.cast()), key_map) };
    let direct = reader.direct()?;
    // SAFETY: the declaration has a name.
    unsafe { direct.check_types(reader.spec.key_name) }?;
    let Some(by_key) = key_index(&direct.rel, direct.btree, direct.b, direct.a)? else {
        return Ok(ptr::null_mut());
    };
    let memory = PairMemory::new(c"scope pairs", 1)?;
    let mut pairs = memory.lent().spool(Spooled::PairsAndKeys)?;
    let (member, key) = (reader.member_column(&direct.rel, direct.a)?, reader.key_column(&direct.rel, direct.b)?);
    reader
        .probe(&direct.rel, &by_key, member, key)?
        .put_each(keys, &mut PairSink { spool: &mut pairs, filter: None, key_first: false })?;
    if reader.is_joined() && !reader.probe_hops(keys, memory.lent(), &mut pairs)? {
        return Ok(ptr::null_mut());
    }
    pair_map(c"scope pair map", &memory, pairs, reader.is_multiset()?)
}
/// The pairs that the changed members have now, null when no index finds them.
///
/// # Safety
/// The parts are open.
pub(crate) unsafe fn probe_edited(p: &CScopeParts) -> Result<*mut SiftScopePairMapC, SiftError> {
    // SAFETY: the parts keep their relations, their configuration, the snapshot, the maps and the lists.
    let (reader, changed, wanted) = unsafe {
        let sc = &*p.sc;
        let owner = if sc.owner.is_null() { p.rel } else { sc.owner.cast() };
        let members = sift_f2s_mem_map(sc.mem.cast());
        let reader = PairReader::new(&*p.heap, &*owner, &*sc.spec, &*p.snap, members, p.km);
        let wanted = (!p.keys.is_empty()).then(|| &*p.keys);
        (reader, opt_slice(p.pair_changed.get(), p.npair_changed.get() as usize), wanted)
    };
    let memory = PairMemory::new(c"scope pair edits", 1)?;
    let mut pairs = memory.lent().spool(Spooled::PairsAndKeys)?;
    let Some(mut _visits) = reader.put_changed(changed, wanted, &mut pairs)? else {
        return Ok(ptr::null_mut());
    };
    if reader.is_joined() {
        let Some(hops) = reader.put_changed_hops(changed, wanted, memory.lent(), &mut pairs)? else {
            return Ok(ptr::null_mut());
        };
        _visits += hops;
    }
    let multiset = reader.is_multiset()?;
    let map = pair_map(c"scope pair edit map", &memory, pairs, multiset)?;
    #[cfg(feature = "testing")]
    debug1_str(&format!(
        "scope pair edit probe: changed={} visits={_visits} pairs={} multiset={} coded={}",
        changed.len(),
        // SAFETY: the map is new.
        unsafe { (*map).npairs },
        u8::from(multiset),
        u8::from(reader.members.is_some())
    ));
    Ok(map)
}

sift_pg_base::from_zeros!(CConnKeysFull);
