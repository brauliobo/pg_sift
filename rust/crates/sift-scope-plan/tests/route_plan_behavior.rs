use sift_scope_plan::route_plan::{
    ROUTE_SHARE_MAX, RouteMemoCaches, RouteMemoKey, RouteShareMemoEntry, RouteWhyCode, card_route_share,
    rank_and_combine_routes, route_cand_better,
};

use sift_scope_plan::scan::source_scan_price;

#[test]
fn routed_scan_charges_each_partition() {
    let price = source_scan_price(1, true, 4, 8, 3, 12.0, 0.0, 1.0, 20.0, 5.0, 0.0, false, 0, false, false, false, 0.0);
    assert_eq!(price, 26.0);
}

#[test]
fn card_route_share_yao_and_refusals() {
    assert_eq!(card_route_share(false, 100, 100_000, 0.2, 0.05), (1.0, RouteWhyCode::NoCardStats));
    assert_eq!(card_route_share(true, 100, 100_000, 0.2, 1.0), (1.0, RouteWhyCode::EstShareGeOne));
    // Low overlap (sorted) with small row_share should route well below 0.60.
    let (sh_sorted, why_sorted) = card_route_share(true, 100, 100_000, 0.01, 0.05);
    assert_eq!(why_sorted, RouteWhyCode::None);
    assert!(sh_sorted > 0.05 && sh_sorted < 0.10, "got {sh_sorted}");

    // High overlap (scattered across granules) should exceed ROUTE_SHARE_MAX and refuse.
    let (sh_scattered, why_scattered) = card_route_share(true, 100, 100_000, 1.0, 0.05);
    assert_eq!(sh_scattered, 1.0);
    assert_eq!(why_scattered, RouteWhyCode::EstShareGtMax);
    assert!((ROUTE_SHARE_MAX - 0.60).abs() < 1e-12);
}

#[test]
fn route_memo_caches_invalidation_and_ranking() {
    let mut caches = RouteMemoCaches::new();
    let k1 = RouteMemoKey { relid: 10, summary_oid: 20, ord: 0, member_col: 2, keys: vec![1, 2, 3] };
    let e1 = RouteShareMemoEntry {
        inval: 7,
        cid: 3,
        join_share_bp: 500,
        used_join_share: true,
        share: 0.12,
        why: RouteWhyCode::None,
    };
    caches.put_share(1, 64, k1.clone(), e1);
    assert_eq!(caches.get_share(1, 64, 7, 3, &k1, 500).map(|e| e.share), Some(0.12));
    // Different join_share_bp misses when used_join_share is true.
    assert!(caches.get_share(1, 64, 7, 3, &k1, 600).is_none());
    // Different inval or epoch misses.
    assert!(caches.get_share(1, 64, 8, 3, &k1, 500).is_none());
    assert!(caches.get_share(2, 64, 7, 3, &k1, 500).is_none());

    // Exact cache.
    caches.put_exact(1, 64, k1.clone(), 7, 3, 0.25);
    assert_eq!(caches.get_exact(1, 64, 7, 3, &k1), Some(0.25));
    assert_eq!(caches.get_exact(1, 64, 7, 4, &k1), None);

    // Candidate ranking & multi-route combination.
    assert!(route_cand_better(0.1, false, 0.2, true));
    assert!(route_cand_better(0.2, true, 0.2, false));
    assert!(!route_cand_better(0.2, false, 0.2, true));

    let shares = [0.5, 0.2, 0.2];
    let onces = [false, false, true];
    let needs = [false, false, false];
    let mut order = [0i32; 3];
    let (combined, clear_why) = rank_and_combine_routes(&shares, &onces, &needs, &mut order);
    assert_eq!(order, [2, 1, 0]);
    assert!((combined - 0.02).abs() < 1e-12);
    assert!(clear_why);

    // First-ranked candidate needing join_share returns sentinel -1.0.
    let needs2 = [false, false, true];
    let (c2, cw2) = rank_and_combine_routes(&shares, &onces, &needs2, &mut order);
    assert_eq!(c2, -1.0);
    assert!(cw2);
}
