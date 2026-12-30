use sift_host::pg_consts::SAGG_SRC_ATTR;
use sift_host::pg_consts_shared::{SAGG_SRC_DIM, SAGG_SRC_ELEM};
use sift_planner::star_intersect::{
    CSiftStarXDimMeta, STAR_MAX_DIMS, STAR_MAX_KEYS, StarDimSummary, StarIntersectPlan,
};

fn dim_keyed_by(source: u32, attno: i32, dim: i32, slot: i32) -> CSiftStarXDimMeta {
    CSiftStarXDimMeta {
        mode: 0,
        nkeys: 1,
        kx: [0; STAR_MAX_KEYS],
        fsrc: [source; STAR_MAX_KEYS],
        fatt: [attno; STAR_MAX_KEYS],
        fdim: [dim; STAR_MAX_KEYS],
        fslot: [slot; STAR_MAX_KEYS],
        ftype: [0; STAR_MAX_KEYS],
        ktype: [0; STAR_MAX_KEYS],
    }
}

fn same_key(a: CSiftStarXDimMeta, b: CSiftStarXDimMeta) -> bool {
    StarIntersectPlan::new(&[a, b], [StarDimSummary::default(); STAR_MAX_DIMS])
        .keys_match(0, 0, 1, 0)
}

#[test]
fn keys_match_only_when_they_read_the_same_source() {
    for (source, a, b, same) in [
        (SAGG_SRC_ATTR, (3, 0, 0), (3, 1, 1), true),
        (SAGG_SRC_ATTR, (3, 0, 0), (4, 0, 0), false),
        (SAGG_SRC_ELEM, (0, 0, 2), (0, 1, 2), true),
        (SAGG_SRC_ELEM, (0, 0, 2), (0, 0, 3), false),
        (SAGG_SRC_DIM, (0, 1, 2), (0, 1, 2), true),
        (SAGG_SRC_DIM, (0, 0, 2), (0, 1, 2), false),
    ] {
        let [a, b] = [a, b].map(|(attno, dim, slot)| dim_keyed_by(source, attno, dim, slot));
        assert_eq!(same_key(a, b), same, "source {source}: {a:?} {b:?}");
    }
}
