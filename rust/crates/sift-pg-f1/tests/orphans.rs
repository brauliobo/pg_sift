#![cfg(feature = "host-pg")]
use sift_pg_f1::store::inspect::OrphanBlocks;

#[test]
fn only_unreferenced_runs_survive_the_locked_recheck() {
    for start in [0, 60, 127] {
        for candidates in 0u32..256 {
            let mut set = OrphanBlocks { generations: Default::default(), words: vec![0; 3] };
            for i in 0..8 {
                if candidates & (1 << i) != 0 {
                    sift_abi::bits::bit_set(&mut set.words, start + i);
                }
            }
            for claimed in 0u32..256 {
                let mut live = [0; 3];
                for i in 0..8 {
                    if claimed & (1 << i) != 0 {
                        sift_abi::bits::bit_set(&mut live, start + i);
                    }
                }
                let runs = set.extents(&live);
                assert!(runs.windows(2).all(|w| w[0].start + w[0].nblocks < w[1].start));
                let blocks = runs.iter().flat_map(|e| e.start..e.start + e.nblocks);
                assert!(blocks.eq((0..8).filter(|i| candidates & !claimed & (1 << i) != 0).map(|i| start as u32 + i)));
            }
            assert_eq!(set.extents(&[]).iter().map(|e| e.nblocks).sum::<u32>(), candidates.count_ones());
        }
    }
}
