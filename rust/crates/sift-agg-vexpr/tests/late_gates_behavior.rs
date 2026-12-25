use std::collections::HashMap;
use std::convert::Infallible;

use sift_agg_vexpr::ast_host::PgPtr;
use sift_agg_vexpr::late_gates::{GateKind, GateNode, LateGateHost, gates_late};

const LATE: PgPtr = 100;
const HELD: PgPtr = 101;
const FOREIGN: PgPtr = 102;

/// Nodes by id; a node reads late or foreign when any leaf under it does.
struct Tree(HashMap<PgPtr, (GateKind, Vec<PgPtr>)>);

impl Tree {
    fn holds(&self, n: PgPtr, leaf: PgPtr) -> bool {
        n == leaf
            || self
                .0
                .get(&n)
                .is_some_and(|(_, k)| k.iter().any(|&c| self.holds(c, leaf)))
    }
}

impl LateGateHost for Tree {
    type Err = Infallible;

    fn node(&mut self, n: PgPtr) -> Result<GateNode, Infallible> {
        let (kind, kids) = self
            .0
            .get(&n)
            .cloned()
            .unwrap_or((GateKind::Other, Vec::new()));
        Ok(GateNode { kind, kids })
    }

    fn reads_late(&mut self, n: PgPtr) -> Result<bool, Infallible> {
        Ok(self.holds(n, LATE))
    }

    fn reads_foreign(&mut self, n: PgPtr) -> Result<bool, Infallible> {
        Ok(self.holds(n, FOREIGN))
    }
}

#[test]
fn late_reads_refuse_only_behind_a_gate() {
    use GateKind::{Case, FirstAlways, Json, LateralCase, Opaque, Other, RowCompare};
    let cases: &[(GateKind, &[PgPtr], bool)] = &[
        (Other, &[LATE, HELD], false),
        (FirstAlways, &[LATE, HELD], false),
        (FirstAlways, &[HELD, LATE], true),
        (FirstAlways, &[LATE, FOREIGN], true),
        (Case, &[0, LATE, HELD, HELD], false),
        (Case, &[0, HELD, LATE, HELD], true),
        (Case, &[0, HELD, HELD, LATE], true),
        (Case, &[HELD, LATE, HELD, HELD], true),
        (Case, &[LATE, HELD, HELD, HELD], false),
        (RowCompare, &[LATE, HELD, LATE, HELD], false),
        (RowCompare, &[HELD, LATE, HELD, HELD], true),
        (Json, &[LATE, HELD], false),
        (Json, &[HELD, LATE], true),
        (Opaque, &[HELD, LATE], false),
        (Opaque, &[LATE, FOREIGN], true),
        (LateralCase, &[LATE, FOREIGN], false),
    ];
    for &(kind, kids, want) in cases {
        let mut tree = Tree(HashMap::from([(1, (kind, kids.to_vec()))]));
        let Ok(got) = gates_late(&mut tree, 1);
        assert_eq!(got, want, "{kind:?} {kids:?}");
    }
}

#[test]
fn a_gate_holds_for_everything_under_it() {
    let mut tree = Tree(HashMap::from([
        (1, (GateKind::FirstAlways, vec![HELD, 2])),
        (2, (GateKind::Other, vec![LATE])),
    ]));
    let Ok(got) = gates_late(&mut tree, 1);
    assert!(got);
}
