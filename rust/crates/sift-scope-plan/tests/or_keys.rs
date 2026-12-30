use sift_scope_plan::or_keys::{Arm, Candidate, Disjunction, Restriction};

fn equal(vals: &[usize]) -> Restriction {
    Restriction::Equal {
        elemtype: 23,
        collid: 0,
        vals: vals.to_vec(),
    }
}

fn arm(terms: Vec<(usize, Restriction)>) -> Arm {
    let mut arm = Arm::new(2, 3, terms.len());
    for (col, term) in terms {
        arm.restrict(col, term);
    }
    arm
}

#[test]
fn common_columns_keep_the_tightest_bound_per_arm() {
    let mut plan = Disjunction::default();
    assert!(plan.include(arm(vec![
        (0, equal(&[1, 2, 3])),
        (1, equal(&[4])),
        (0, equal(&[1]))
    ])));
    assert!(plan.include(arm(vec![(0, equal(&[1, 3]))])));
    assert!(!plan.exact);
    assert!(!plan.empty);
    assert_eq!(
        plan.candidates,
        Some(vec![
            Some(Candidate {
                elemtype: 23,
                collid: 0,
                vals: vec![1, 1, 3],
                allow_null: false
            }),
            None
        ])
    );
}

#[test]
fn null_and_equality_are_order_independent() {
    for reverse in [false, true] {
        let mut arms = [
            arm(vec![(1, Restriction::Null)]),
            arm(vec![(1, equal(&[7]))]),
        ];
        if reverse {
            arms.reverse();
        }
        let mut plan = Disjunction::default();
        for a in arms {
            assert!(plan.include(a));
        }
        assert!(plan.exact);
        assert_eq!(
            plan.candidates,
            Some(vec![
                None,
                Some(Candidate {
                    elemtype: 23,
                    collid: 0,
                    vals: vec![7],
                    allow_null: true
                })
            ])
        );
    }
}

#[test]
fn incompatible_or_unbounded_arms_drop_the_key() {
    for term in [
        Restriction::Equal {
            elemtype: 20,
            collid: 0,
            vals: vec![3],
        },
        Restriction::Equal {
            elemtype: 23,
            collid: 1,
            vals: vec![3],
        },
        equal(&[3, 4]),
        Restriction::NotNull,
    ] {
        let mut plan = Disjunction::default();
        assert!(plan.include(arm(vec![(0, equal(&[1, 2]))])));
        assert!(!plan.include(arm(vec![(0, term)])));
        assert!(!plan.empty);
    }
}

#[test]
fn only_safe_contradictions_prove_emptiness() {
    for terms in [
        vec![(0, Restriction::NullComparison)],
        vec![(0, equal(&[]))],
        vec![(0, Restriction::Null), (0, Restriction::NotNull)],
        vec![(0, equal(&[1])), (0, Restriction::Null)],
    ] {
        let mut plan = Disjunction::default();
        assert!(plan.include(arm(terms)));
        assert!(plan.empty);
        let mut unknown = Arm::new(2, 3, 2);
        unknown.constant(true);
        unknown.unsupported();
        assert!(plan.include(unknown));
        assert!(!plan.empty);
        assert!(!plan.exact);
    }
}
