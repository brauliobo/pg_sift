//! Additional safe-Rust planner and runtime engines for `route_plan.c`,
//! `cover.c`, `host.c`, and `path.c` to keep all C files ultra-thin.

use crate::cte_plan::pg::PgAstHost;

use crate::scope_plan::ScopeHostExt;

/// Extension opcodes for `host.c` (`run_route_same` + `run_scope_unread`).
pub(crate) const HO_ROUTE_NODE: u32 = 306;

/// Matches `sift_agg_scope_route_same` in `src/agg/scope/host.c`.
pub fn run_route_same<H: PgAstHost>(h: &H, mut a: u64, mut b: u64) -> Result<bool, H::Error> {
    while a != 0 && b != 0 {
        let na = h.ext0(HO_ROUTE_NODE, a, 0, 0)?;
        let nb = h.ext0(HO_ROUTE_NODE, b, 0, 0)?;
        if na[0] != nb[0] || (na[1] == 0) != (nb[1] == 0) {
            return Ok(false);
        }
        if na[1] != 0 && !h.sexpr_eq(na[1], nb[1])? {
            return Ok(false);
        }
        a = na[2];
        b = nb[2];
    }
    Ok(a == 0 && b == 0)
}
