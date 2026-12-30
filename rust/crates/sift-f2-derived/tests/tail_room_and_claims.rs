use sift_f2_derived::dir_codec::{
    SplitClaim, TailExtent, TailPartMeta, TailRoom, batch_tail_meta_need, plan_split_claims,
};
use sift_f2_derived::schedule_exec::{LiveTailPageAction, SIFT_PT_DATA, classify_live_tail_page};

fn extent(start: u32, nblocks: u32) -> TailExtent {
    TailExtent { start, nblocks }
}

fn blocks(extents: &[TailExtent]) -> Vec<u32> {
    extents.iter().flat_map(|e| e.start..e.start + e.nblocks).collect()
}

#[test]
fn tail_room_hands_out_every_block_once_in_order() {
    let room = [extent(10, 3), extent(20, 0), extent(30, 5), extent(40, 1)];
    let all = blocks(&room);
    for size in 1..=all.len() + 1 {
        let mut left = TailRoom::new(&room);
        let mut got = Vec::new();
        while got.len() < all.len() {
            let limit = left.remaining();
            let taken: Vec<_> = left.take(size as u64).collect();
            assert!(!taken.is_empty() && taken.len() <= limit);
            let taken = blocks(&taken);
            assert_eq!(taken.len(), size.min(all.len() - got.len()));
            got.extend(taken);
        }
        assert_eq!(got, all);
        assert_eq!(left.take(1).count(), 0);
    }
}

#[test]
fn split_claims_cover_the_part_and_add_up_in_the_loads() {
    let starts: [&[u64]; 4] = [&[0, 0, 0], &[7, 2, 0], &[100, 0, 3], &[5]];
    for start in starts {
        for ng in [1u32, 2, 7, 64, 1000] {
            for cap in [0u64, 4, 5000] {
                let mut loads = start.to_vec();
                let claims: Vec<SplitClaim> = plan_split_claims(ng, &mut loads, cap, u64::from(ng)).collect();
                let mut at = 0;
                let mut want = start.to_vec();
                for c in &claims {
                    assert_eq!(c.first, at);
                    assert!(c.end > c.first);
                    at = c.end;
                    want[c.owner] += u64::from(c.end - c.first);
                }
                assert_eq!((at, &loads), (ng, &want), "{start:?} {ng} {cap}");
            }
        }
    }
}

#[test]
fn a_part_that_fits_the_cap_goes_to_the_least_loaded_worker() {
    let mut loads = [4, 1, 3];
    let claims: Vec<_> = plan_split_claims(5, &mut loads, 6, 5).collect();
    let whole = SplitClaim { owner: 1, first: 0, end: 5 };
    assert_eq!((claims, loads), (vec![whole], [4, 6, 3]));
}

#[test]
fn tail_meta_need_counts_a_header_and_spilled_extents_per_part() {
    let part = |total_extents, extents_off| TailPartMeta { total_extents, extents_off, inline_meta_len: 0 };
    let need = |parts: &[TailPartMeta], nto| batch_tail_meta_need(parts.iter().copied(), 3, nto, 10);
    assert_eq!(need(&[], 5), 3);
    assert_eq!(need(&[part(1, 0), part(1, 0)], 0), 5);
    assert_eq!(need(&[part(4, u32::MAX)], 3), 3 + 1 + 2);
}

#[test]
fn a_tail_page_names_the_first_record_of_its_part() {
    let find = |page_gen, skip| classify_live_tail_page(SIFT_PT_DATA, page_gen, skip, 8, &[], [5, 9, 9].into_iter());
    assert_eq!(find(9, 0), (LiveTailPageAction::CheckRecord, 1));
    assert_eq!(find(4, 0), (LiveTailPageAction::CheckMetaBlock, 0));
    assert_eq!(find(9, 9), (LiveTailPageAction::None, 0));
}
