use crate::cd::gc_orch::cdfo_fold_gens_collect_rs;
pub use crate::cd::gc_orch::sift_rs_col_delta_gc;
pub use crate::cd::gc_orch::sift_rs_col_delta_oldest;
use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};
use sift_table_f2::col_delta::fold_engine::FoldDensityItem;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaGc {
    pub gone: bool,
    pub bytes_written: u64,
}
sift_pg_base::from_zeros!(CSiftColDeltaGc);
fn sort_density(slice: &mut [FoldDensityItem]) {
    sift_host::sort::sort_unstable_by(&mut slice[..], &mut |x, y| {
        let left = (x.patches as f64) * (y.bytes as f64);
        let right = (y.patches as f64) * (x.bytes as f64);
        if left != right {
            if left > right { core::cmp::Ordering::Less } else { core::cmp::Ordering::Greater }
        } else if x.remaps != y.remaps {
            y.remaps.cmp(&x.remaps)
        } else {
            x.part_gen.cmp(&y.part_gen)
        }
    });
}
pub unsafe fn sift_rs_col_delta_fold_gens(
    rel: *mut sift_abi::HostRel,
    entry: &SiftPartitionEntry,
    parts: &[SiftPartDesc],
    horizon: u64,
    fold_short: bool,
    gens: &mut Vec<u64>,
) -> Result<(), sift_host::SiftError> {
    let mut rank = unsafe { cdfo_fold_gens_collect_rs(rel, entry, parts, horizon, fold_short)? };
    sort_density(&mut rank);
    let mut listed: std::collections::HashSet<_> = gens.iter().copied().collect();
    gens.extend(
        rank.into_iter().filter(|d| (d.patches != 0 || d.remaps != 0) && listed.insert(d.part_gen)).map(|d| d.part_gen),
    );
    Ok(())
}
