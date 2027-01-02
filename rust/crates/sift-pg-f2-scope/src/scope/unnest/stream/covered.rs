//! The parts of the data whose rows other plans have already folded for some arms.

use crate::f2::scope::unnest::run::abi::*;
use crate::shared::{CSiftF2ExtBatch, CSiftF2GranOffer, CSiftTwoGranCov, CSiftVec};
use core::ffi::{c_int, c_void};
use sift_abi::agg::SVEC_I32;
use sift_abi::handles::SiftF2GranOffer;
use sift_f2_agg::unnest::parallel_streams::{ApplyTwoCovDatesArgs, apply_two_cov_dates};
use sift_pg_base::guard::opt_slice;

/// The entry for a granule that stands for all granules of its part.
const WHOLE_PART: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
pub(crate) struct StreamCoverage<'a>(&'a CUnnestCoverage);

const fn hash(part: u64, granule: u32) -> u32 {
    let mut x = part ^ (granule as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (x ^ (x >> 31)) as u32
}

impl<'a> StreamCoverage<'a> {
    /// # Safety
    /// The entries and the hash table of the coverage have the lengths that it states.
    pub(crate) const fn new(coverage: &'a CUnnestCoverage) -> Self {
        Self(coverage)
    }

    fn entries(&self) -> &'a [CSiftTwoGranCov] {
        unsafe { opt_slice(self.0.entries, self.0.nentries.max(0) as usize) }
    }

    fn entry(&self, part: u64, granule: u32) -> Option<&'a CSiftTwoGranCov> {
        if self.0.nentries == 0 || self.0.ht.is_null() {
            return None;
        }
        let slots = unsafe { opt_slice(self.0.ht, self.0.hmask as usize + 1) };
        let mut at = (hash(part, granule) & self.0.hmask) as usize;
        while slots[at] != 0 {
            let entry = &self.entries()[slots[at] as usize - 1];
            if entry.part_gen == part && entry.granule == granule {
                return Some(entry);
            }
            at = (at + 1) & self.0.hmask as usize;
        }
        None
    }

    fn find(&self, part: u64, granule: u32) -> Option<&'a CSiftTwoGranCov> {
        self.entry(part, granule).or_else(|| self.entry(part, WHOLE_PART))
    }

    /// No arm needs the granule.
    const fn skips(&self, entry: &CSiftTwoGranCov) -> bool {
        entry.whole_granule && entry.arm_mask & self.0.all_arms_mask == self.0.all_arms_mask
    }

    /// Some granules are covered for some arms only.
    pub(crate) const fn partly(&self) -> bool {
        self.0.partial_arms
    }

    /// The arms that need the rows of a batch.
    pub(crate) fn open_arms(&self, batch: &CSiftF2ExtBatch) -> u32 {
        let part = unsafe { batch.part.as_ref() };
        let entry = part.and_then(|part| self.find(part.part_gen, batch.granule)).filter(|entry| entry.whole_granule);
        self.0.all_arms_mask & !entry.map_or(0, |entry| entry.arm_mask)
    }

    /// Makes a run leave out what is covered. `false` when it does not read the date that this needs.
    pub(crate) fn bind(&self, run: &mut CUnRun) -> bool {
        let columns = unsafe { opt_slice(run.cols, run.ncols as usize) };
        let by_date = self.entries().iter().any(|entry| !entry.whole_granule && entry.nmonths > 0);
        let is_date = |c: &CUnCol| c.leaf == self.0.date_leaf && !c.month && !c.json && c.mask == 0;
        let date = by_date.then(|| columns.iter().position(is_date));
        run.two_cov = self.0;
        run.cov_date_col = date.flatten().map_or(-1, |at| at as c_int);
        run.ps.gran_sink = Some(skip_granule);
        run.ps.gran_arg = core::ptr::from_ref(self.0).cast_mut().cast();
        date != Some(None)
    }
}

unsafe extern "C" fn skip_granule(coverage: *mut c_void, offer: *const SiftF2GranOffer) -> bool {
    // SAFETY: `bind` gave the coverage to the scan that calls this with the granule it offers.
    let (covered, part, g) = unsafe {
        let offer = &*offer.cast::<CSiftF2GranOffer>();
        (StreamCoverage(&*coverage.cast()), crate::shared::GranuleOffer::new(*offer).read_gen(), offer.g)
    };
    covered.find(part, g).is_some_and(|entry| covered.skips(entry))
}

crate::scope::leaf::pg_safe_fns! {
/// Takes the covered rows out of the active rows of a run. `false` when no row is left for sure.
///
/// # Safety
/// The run belongs to the scan that delivered the batch.
pub(crate) fn leave_out_covered(run: &mut CUnRun, batch: &CSiftF2ExtBatch, words: usize) -> bool {
            let (Some(coverage), Some(part)) = (run.two_cov.as_ref(), batch.part.as_ref()) else {
            return true;
        };
        if run.cov_date_col < 0 {
            return true;
        }
        let covered = StreamCoverage(coverage);
        let known = run.cov_cache_valid && run.cov_cache_gen == part.part_gen && run.cov_cache_g == batch.granule;
        if !known {
            let entry = covered.find(part.part_gen, batch.granule);
            (run.cov_cache_gen, run.cov_cache_g, run.cov_cache_valid) = (part.part_gen, batch.granule, true);
            run.cov_cache_entry = entry.map_or(core::ptr::null(), core::ptr::from_ref);
        }
        let Some(entry) = run.cov_cache_entry.as_ref() else {
            return true;
        };
        if entry.whole_granule || entry.nmonths == 0 {
            return !covered.skips(entry);
        }
        let (at, months) = (run.cov_date_col as usize, entry.nmonths as usize);
        let column = opt_slice(run.pcol, at + 1)[at] as usize;
        let dates: &CSiftVec = &opt_slice(batch.col, column + 1)[column];
        let (rows, is_i32) = (words * 64, dates.ty() == SVEC_I32);
        let valid = !dates.all_valid && !dates.valid_mut_ptr().is_null();
        apply_two_cov_dates(ApplyTwoCovDatesArgs {
            mask: &mut run.bs.mask[..words],
            words,
            is_i32,
            dates_i32: opt_slice(dates.data_mut_ptr().cast(), if is_i32 { rows } else { 0 }),
            dates_i64: opt_slice(dates.data_mut_ptr().cast(), if is_i32 { 0 } else { rows }),
            date_valid: valid.then(|| opt_slice(dates.valid_mut_ptr(), words)),
            day_lo: opt_slice(entry.day_lo, months),
            day_hi: opt_slice(entry.day_hi, months),
        })

}
}
