//! The pairs of given keys, found through an index.
use super::pair_scan::{PairColumn, PairScan, Side};
use crate::scope::store::Phase;
use crate::scope::store::over::probe_cache::ProbedPairs;
use crate::scope::store::spool::ScopeSpool;
use sift_abi::{HostRel, HostSnap};
use sift_f2_cube::pcontrib_order::ViaGroupRun;
use sift_host::SiftError;

/// The codes of one search that are kept for the next statement.
const CACHED_CODES: usize = 65_536;
/// The keys of one search.
const KEYS_AT_ONCE: usize = 512;

/// Where the pairs of a probe go: those whose code is in `filter`, in the order that the spool wants.
pub(crate) struct PairSink<'s, 'm> {
    pub(crate) spool: &'s mut ScopeSpool<'m>,
    pub(crate) filter: Option<&'s [i64]>,
    pub(crate) key_first: bool,
}
impl PairSink<'_, '_> {
    fn allows(&self, code: i64) -> bool {
        self.filter.is_none_or(|filter| filter.binary_search(&code).is_ok())
    }
    pub(crate) fn put(&mut self, code: i64, key: i64) -> Result<(), SiftError> {
        if self.allows(code) { self.put_allowed(code, key) } else { Ok(()) }
    }
    fn put_allowed(&mut self, code: i64, key: i64) -> Result<(), SiftError> {
        let (first, second) = if self.key_first { (key, code) } else { (code, key) };
        self.spool.put(first, second)
    }
}

/// Finds the codes of one column by the key in another.
pub(crate) struct KeyProbe<'a> {
    scan: PairScan<'a, 1>,
    /// What the cache knows the answers by, none when a key map coded them.
    source: Option<ProbedPairs<'a>>,
    cached: u64,
}
impl<'a> KeyProbe<'a> {
    pub(crate) fn open(
        rel: &'a HostRel,
        index: &'a HostRel,
        snap: &'a HostSnap,
        code: PairColumn<'a>,
        key: PairColumn<'a>,
    ) -> Result<Self, SiftError> {
        let native = !code.map().is_some() && !key.map().is_some();
        let source = native.then(|| ProbedPairs::new(rel, index, snap, code.attnum(), key.attnum())).flatten();
        Ok(Self { scan: PairScan::open(rel, index, snap, code, key, [Side::B])?, source, cached: 0 })
    }
    pub(crate) fn visits(&self) -> u64 {
        self.scan.visits() + self.cached
    }
    pub(crate) fn each(
        &mut self,
        key: i64,
        mut found: impl FnMut(i64) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        if let Some(codes) = self.source.as_ref().and_then(|source| source.cached(key)) {
            self.cached += codes.len() as u64;
            return codes.into_iter().try_for_each(found);
        }
        let mut kept = self.source.is_some().then(Vec::new);
        let mut rows = self.scan.seek([key])?;
        while let Some(row) = rows.next()? {
            if row.b()? != key {
                continue;
            }
            let code = row.a()?;
            found(code)?;
            kept = kept.filter(|codes| codes.len() < CACHED_CODES);
            if let Some(codes) = &mut kept {
                codes.push(code);
            }
        }
        if let (Some(source), Some(codes)) = (&self.source, kept) {
            source.keep(key, codes)?;
        }
        Ok(())
    }
    /// The pairs of the keys, one key after the other.
    pub(crate) fn put_each(&mut self, keys: &[i64], out: &mut PairSink<'_, '_>) -> Result<(), SiftError> {
        keys.iter().try_for_each(|&key| self.each(key, |code| out.put(code, key)))
    }
    /// The pairs of the keys, many keys in one search.
    pub(crate) fn put_any(&mut self, keys: &[i64], out: &mut PairSink<'_, '_>) -> Result<(), SiftError> {
        if keys.len() == 1 {
            return self.put_each(keys, out);
        }
        for keys in keys.chunks(KEYS_AT_ONCE) {
            let mut rows = self.scan.seek_any(keys)?;
            while let Some(row) = rows.next()? {
                out.put(row.a()?, row.b()?)?;
            }
        }
        Ok(())
    }
    /// The codes of each group, paired with the members that `groups` has for it.
    pub(crate) fn put_via(&mut self, groups: &mut ScopeSpool<'_>, out: &mut PairSink<'_, '_>) -> Result<(), SiftError> {
        Phase::ProbeVia.visit();
        groups.sort()?;
        let mut next = groups.next_pair()?;
        let mut end = 0u64;
        let mut run = ViaGroupRun::new();
        while let Some((group, _)) = next {
            Phase::NextGroup.visit();
            let start = end;
            run.reset();
            while let Some((_, member)) = next.filter(|&(other, _)| other == group) {
                sift_pg_base::pg::error::check_interrupts()?;
                run.push_sorted(member);
                end += 1;
                next = groups.next_pair()?;
            }
            self.each(group, |code| {
                if !out.allows(code) {
                    return Ok(());
                }
                Phase::EmitKeys.visit();
                if let Some(members) = run.materialized_ents() {
                    return members.iter().try_for_each(|&member| {
                        sift_pg_base::pg::error::check_interrupts()?;
                        out.put_allowed(code, member)
                    });
                }
                groups.seek(start)?;
                let mut previous = None;
                for _ in start..end {
                    sift_pg_base::pg::error::check_interrupts()?;
                    let Some((_, member)) = groups.next_pair()? else {
                        return Err(SiftError::invariant("short scope group run"));
                    };
                    if previous.replace(member) != Some(member) {
                        out.put_allowed(code, member)?;
                    }
                }
                groups.seek(if next.is_some() { end + 1 } else { end })
            })?;
        }
        Ok(())
    }
}
