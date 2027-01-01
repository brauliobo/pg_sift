#[cfg(feature = "host-pg")]
use crate::dml::store_ks::CSiftFreeExtent;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
pub static SPACE_WRITTEN: AtomicU64 = AtomicU64::new(0);
pub static SPACE_EXCLUSIVE: AtomicBool = AtomicBool::new(false);
pub static SPACE_LIMIT: AtomicU32 = AtomicU32::new(u32::MAX);
pub fn sift_store_space_written() -> u64 {
    SPACE_WRITTEN.load(Ordering::Relaxed)
}
#[cfg(feature = "host-pg")]
pub(crate) struct FreeProfile {
    runs: Vec<(u32, u32, i64)>,
    min_run: u32,
}
#[cfg(feature = "host-pg")]
impl FreeProfile {
    pub(crate) fn new(mut items: Vec<CSiftFreeExtent>, min_run: u32) -> Self {
        sift_host::sort::sort_unstable_by_key(&mut items, |e| e.start);
        let mut total = 0;
        let runs = items
            .into_iter()
            .map(|item| {
                total += i64::from(item.nblocks);
                (item.start, item.start + item.nblocks, total)
            })
            .collect();
        Self { runs, min_run }
    }
    pub(crate) fn below(&self, limit: u32) -> i64 {
        let n = self.runs.partition_point(|&(_, end, _)| end <= limit);
        let mut blocks = self.runs[..n].last().map_or(0, |run| run.2);
        if let Some(&(start, _, _)) = self.runs.get(n) {
            let below = limit.saturating_sub(start);
            if below >= self.min_run {
                blocks += i64::from(below);
            }
        }
        blocks
    }
}
