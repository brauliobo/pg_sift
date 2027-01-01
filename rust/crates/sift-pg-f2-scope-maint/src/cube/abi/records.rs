use super::{NodeRecC, SiftPairCkptV2HdrC, SiftScopeExclKeyC, SiftScopeMonthBucketC, SiftScopeSecEntryC};

sift_pg_f2_storage::records! {
    SiftScopeExclKeyC {
        key_ord, all_len, all_off, nyears, nmonths, year_dir_off, month_dir_off, pad, ring_excl_mask,
    }
    NodeRecC { d, pm_ord, block_len, block_off, first_arrival, pad, part_id, part_gen }
    SiftScopeMonthBucketC { month_id, flags, count, data_off }
    SiftPairCkptV2HdrC { magic, version, flags, nmembers, npairs, nblocks, blocks_off, data_off }
    SiftScopeSecEntryC { tag, flags, pad, off, len }
}
