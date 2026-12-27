use sift_scope_plan::union_probe::Membership;
use sift_scope_plan::union_probe::member_lookup;
use sift_scope_plan::union_probe::probes_before_load;

#[test]
fn member_lookup_prefers_changed_members() {
    let members = [i64::MIN, -3, 4, 9, i64::MAX];
    let changed = [4, 7];
    for (member, want) in [
        (i64::MIN, Membership::Present),
        (i64::MAX, Membership::Present),
        (-3, Membership::Present),
        (4, Membership::Changed),
        (7, Membership::Changed),
        (8, Membership::Absent),
    ] {
        assert_eq!(member_lookup(&members, &changed, member), want, "{member}");
    }
    assert_eq!(member_lookup(&[], &[], 1), Membership::Absent);
}

#[test]
fn probes_before_load_weighs_probes_against_the_read() {
    const MB: u64 = 1 << 20;
    for (load_blocks, outer_rows, member_rows, budget, want) in [
        (12, 200.0, 1000.0, MB, 0),
        (3, 1.0, 1000.0, MB, 0),
        (4000, 1000.0, 1000.0, MB, 0),
        (4000, 999.0, 1000.0, MB, 1000),
        (4000, 5.0, 1000.0, MB, 1000),
        (12, 200.0, 40_000.0, MB, u64::MAX),
        (12, 200.0, 1.0, 0, u64::MAX),
    ] {
        let got = probes_before_load(load_blocks, outer_rows, member_rows, budget);
        assert_eq!(
            got, want,
            "{load_blocks} {outer_rows} {member_rows} {budget}"
        );
    }
}
