use super::SIFT_STAT_UNITS_NO_ROLLUP;
use super::host::pp_stat_add;
use core::ffi::CStr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_agg_exec::pipe::sql::sift_stats_rollup_miss;
use sift_pg_base::pg::RelFields;

/// Why stored cells did not answer a unit.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Miss {
    pub slug: &'static CStr,
    /// Another index definition or a VACUUM would let stored cells answer.
    pub fixable: bool,
}
impl Miss {
    pub const fn fixable(slug: &'static CStr) -> Self {
        Self { slug, fixable: true }
    }
    pub const fn lasting(slug: &'static CStr) -> Self {
        Self { slug, fixable: false }
    }
}
/// The first eight different misses of a scan, with the units of each.
#[derive(Copy, Clone, Debug, Default)]
#[repr(C)]
pub struct Misses {
    relid: u32,
    seen: [Option<(Miss, i64)>; 8],
}
impl Misses {
    pub fn relid(&self) -> u32 {
        self.relid
    }
    pub fn seen(&self) -> impl Iterator<Item = Miss> + '_ {
        self.seen.iter().flatten().map(|&(miss, _)| miss)
    }
    pub fn note(&mut self, rel: Option<&HostRel>, miss: Miss) {
        if self.relid == 0 {
            // SAFETY: an open relation.
            self.relid = rel.map_or(0, RelFields::oid);
        }
        if let Some(slot) = self.seen.iter_mut().find(|slot| slot.is_none_or(|(seen, _)| seen == miss)) {
            slot.get_or_insert((miss, 0)).1 += 1;
        }
    }
    pub fn report(&self) -> Result<(), SiftError> {
        let mut total = 0;
        for &(miss, units) in self.seen.iter().flatten() {
            sift_stats_rollup_miss(self.relid, Some(miss.slug), miss.fixable, 1, units);
            total += units;
        }
        if total > 0 {
            pp_stat_add(SIFT_STAT_UNITS_NO_ROLLUP, total as u64)?;
        }
        Ok(())
    }
}
