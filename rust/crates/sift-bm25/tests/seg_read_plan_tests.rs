use sift_bm25::seg_read_plan::{
    CSegReadPlan, sift_rs_merge_term_bytes, sift_rs_seg_postings, sift_rs_seg_read_plan_add,
    sift_rs_seg_read_plan_docs, sift_rs_seg_read_plan_fits, sift_rs_shrink_work_docs,
};

#[test]
fn seg_read_plan_tracks_overlapping_depth_and_budget_fit() {
    let mut plan = CSegReadPlan::default();
    sift_rs_seg_read_plan_add(&mut plan, 10, 30, 1024);
    sift_rs_seg_read_plan_add(&mut plan, 20, 40, 1024);
    sift_rs_seg_read_plan_add(&mut plan, 25, 35, 1024);
    assert_eq!(plan.depth, 3);
    assert_eq!(plan.nedges, 6);
    assert_eq!(plan.inputs, 3072);

    assert!(sift_rs_seg_read_plan_fits(&plan, 1_000_000, 4096, 2048));
    assert!(!sift_rs_seg_read_plan_fits(&plan, 8_000, 4096, 2048));

    let docs = sift_rs_seg_read_plan_docs(&plan, 100_000, 4096, 2048);
    assert!(docs > 0 && docs <= 50_000);
}

#[test]
fn shrink_work_docs_and_budget_helpers() {
    // 5 runs -> target 2 with fanin 2:
    // merges [10,20]->30 (rem 4), [30,30]->60 (rem 3), [40,50]->90 (rem 2) => 30+60+90=180
    let work = sift_rs_shrink_work_docs(&[50, 10, 40, 20, 30], 5, 2, 2);
    assert_eq!(work, 180);
    assert_eq!(sift_rs_shrink_work_docs(&[10, 20], 2, 2, 2), 0);

    assert_eq!(sift_rs_seg_postings(1000, 0), 100);
    assert_eq!(sift_rs_seg_postings(1000, 42), 42);
    assert_eq!(sift_rs_merge_term_bytes(800, 0), 100);
    assert_eq!(sift_rs_merge_term_bytes(800, 16), 40);
}

#[test]
fn segment_cuts_use_volume_before_each_distinct_term() {
    use sift_bm25::seg_read_plan::{SegmentSample, choose_cuts};
    for (terms, minimum, target, expected) in [
        (vec!["date", "apple", "cherry", "banana"], 500, 3, vec!["cherry", "date"]),
        (vec!["a", "b", "b", "b", "c"], 1, 5, vec!["b", "c"]),
        (vec!["a", "b"], 2000, 2, vec![]),
        (vec![], 1, 4, vec![]),
    ] {
        let mut samples: Vec<_> =
            terms.iter().map(|s| SegmentSample { term: s.as_bytes().into(), volume: 1000 }).collect();
        let cuts = choose_cuts(&mut samples, minimum, target);
        assert_eq!(
            cuts.iter().map(|c| c.bytes()).collect::<Vec<_>>(),
            expected.iter().map(|s| s.as_bytes()).collect::<Vec<_>>()
        );
    }
}
