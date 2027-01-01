use crate::pg::{node_ptr, planner_node};
use crate::plan::consts::{INNER_VAR, OUTER_VAR};
use crate::plan::host::join as join_host;
use crate::plan::join::pg::{ExprMutate, pg_var_info};
use crate::plan::join::search::exports::child_resno;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_sys::pg::Node;
#[derive(Debug)]
pub struct JoinRemap<'a> {
    pub outer: PgListRef<'a, Node>,
    pub inner: PgListRef<'a, Node>,
}
impl ExprMutate for JoinRemap<'_> {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        if n == 0 {
            return Ok(0);
        }
        if (join_host::jpg_node_tag(planner_node(&node_ptr(n).cast()))? as u32) == 1 {
            let (relation, attribute, ty, _, tm, co, _) = pg_var_info(planner_node(&node_ptr(n)))?;
            for (varno, tlist) in [(OUTER_VAR, self.outer), (INNER_VAR, self.inner)] {
                let resno = child_resno(tlist, relation, attribute);
                if resno > 0 {
                    let (varno, typid, typmod) = (u64::from(varno), u64::from(ty), tm as u32 as u64);
                    return join_host::complex::make_var(varno, resno as u64, typid, typmod, u64::from(co))
                        .map(|v| v[0]);
                }
            }
        }
        join_host::mutate_expr(n, self)
    }
}
