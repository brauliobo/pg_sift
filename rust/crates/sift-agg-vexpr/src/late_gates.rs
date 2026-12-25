//! Whether a short-circuiting expression gates a read of a late element column behind a
//! value the element pair does not hold (`src/agg/unnest/late.c`): such a gate cannot be
//! replayed for the one member that raised.
//!
//! 100% `#![forbid(unsafe_code)]`.

use crate::ast_host::PgPtr;

/// Shape of one expression node, as the short-circuit analysis reads it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum GateKind {
    /// Kids are `expression_tree_walker`'s.
    Other,
    /// Kids are the results and default of the `CASE` of a lateral arm, which gates nothing.
    LateralCase,
    /// Kids are `[arg, when1, result1, .., default]`; `arg` is `0` for a searched `CASE`.
    Case,
    /// `COALESCE`, `AND`, `OR`: kids are the arguments.
    FirstAlways,
    /// `GREATEST`, `LEAST`: the kids are not looked into.
    Opaque,
    /// Kids are the left then the right columns.
    RowCompare,
    /// Kids are the context item, then what is evaluated on demand.
    Json,
}

#[derive(Clone, Debug)]
pub struct GateNode {
    pub kind: GateKind,
    pub kids: Vec<PgPtr>,
}

/// PostgreSQL reads the analysis needs.
pub trait LateGateHost {
    type Err;

    fn node(&mut self, n: PgPtr) -> Result<GateNode, Self::Err>;
    fn reads_late(&mut self, n: PgPtr) -> Result<bool, Self::Err>;
    fn reads_foreign(&mut self, n: PgPtr) -> Result<bool, Self::Err>;
}

/// Whether PostgreSQL may skip kid `i`, given the kids of a node of `kind`.
fn skippable(kind: GateKind, kids: &[PgPtr], i: usize) -> bool {
    match kind {
        GateKind::Other | GateKind::LateralCase | GateKind::Opaque => false,
        GateKind::Case => i > 1 || (i == 1 && kids[0] != 0),
        GateKind::FirstAlways | GateKind::Json => i > 0,
        GateKind::RowCompare => i != 0 && i != kids.len() / 2,
    }
}

/// Preorder walk in evaluation order; `true` at the first late read that sits behind a gate.
pub fn gates_late<H: LateGateHost>(host: &mut H, root: PgPtr) -> Result<bool, H::Err> {
    let mut todo = vec![(root, false)];
    while let Some((n, gated)) = todo.pop() {
        if n == 0 {
            continue;
        }
        let node = host.node(n)?;
        let refuses = match node.kind {
            GateKind::LateralCase => false,
            GateKind::Other => gated && host.reads_late(n)?,
            _ => host.reads_late(n)? && (gated || host.reads_foreign(n)?),
        };
        if refuses {
            return Ok(true);
        }
        if node.kind == GateKind::Opaque {
            continue;
        }
        for i in (0..node.kids.len()).rev() {
            todo.push((node.kids[i], gated || skippable(node.kind, &node.kids, i)));
        }
    }
    Ok(false)
}
