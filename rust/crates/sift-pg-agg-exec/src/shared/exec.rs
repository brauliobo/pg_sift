use crate::shared::exec_consts::SIFT_AMEM_COUNT;
/// C-ABI mirror of `SiftAggBudget` (`src/agg/ffi.h`, size 120).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggBudget {
    pub total: u64,
    pub reserved: u64,
    pub peak_total: u64,
    pub comp_cur: [u64; SIFT_AMEM_COUNT],
    pub comp_peak: [u64; SIFT_AMEM_COUNT],
}
sift_pg_base::from_zeros!(CSiftAggBudget);

impl CSiftAggBudget {
    /// Updates component `comp` from `*tracked` to `cur` and records new peaks.
    #[inline]
    pub fn update(&mut self, comp: usize, tracked: &mut u64, cur: u64) {
        let prev = *tracked;
        if cur >= prev {
            let add = cur - prev;
            self.comp_cur[comp] = self.comp_cur[comp].wrapping_add(add);
            self.reserved = self.reserved.wrapping_add(add);
            self.comp_peak[comp] = self.comp_peak[comp].max(self.comp_cur[comp]);
            self.peak_total = self.peak_total.max(self.reserved);
        } else {
            let sub = prev - cur;
            self.comp_cur[comp] = self.comp_cur[comp].saturating_sub(sub);
            self.reserved = self.reserved.saturating_sub(sub);
        }
        *tracked = cur;
    }

    /// Remaining bytes available to a component that currently accounts for `self_bytes`.
    #[inline]
    pub const fn room(&self, self_bytes: u64) -> u64 {
        if self.total == u64::MAX {
            return u64::MAX;
        }
        let other = self.reserved.saturating_sub(self_bytes);
        self.total.saturating_sub(other)
    }
}
