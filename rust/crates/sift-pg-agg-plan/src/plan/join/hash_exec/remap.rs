use crate::hooks::child_resno;
use crate::plan::consts::{INNER_VAR, OUTER_VAR};
use crate::plan::host::join as join_host;
use crate::plan::join::pg::{ExprCbHeader, pg_node_tag, pg_var_info};
use sift_abi::PgNode;
use sift_host::SiftError;
#[repr(C)]
#[derive(Debug)]
pub struct JoinRemap {
    hdr: ExprCbHeader,
    otlist: u64,
    itlist: u64,
    only_inner: bool,
}
impl JoinRemap {
    pub fn new(otlist: u64, itlist: u64, only_inner: bool) -> Self {
        Self {
            hdr: ExprCbHeader {
                step: cb_mutate_remap_join_vars,
            },
            otlist,
            itlist,
            only_inner,
        }
    }
}
pub fn cb_mutate_remap_join_vars(ctx: *mut PgNode, n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    let rm = unsafe { &*ctx.cast::<JoinRemap>() };
    if pg_node_tag(n as usize as *mut PgNode)? == 1 {
        let (_, _, ty, _, tm, co, _) = pg_var_info(n as usize as *mut PgNode)?;
        let sides = [
            (OUTER_VAR, if rm.only_inner { 0 } else { rm.otlist }),
            (INNER_VAR, rm.itlist),
        ];
        for (varno, tlist) in sides.into_iter().filter(|side| side.1 != 0) {
            let resno = child_resno(tlist, n)?;
            if resno > 0 {
                let (varno, typid, typmod) = (u64::from(varno), u64::from(ty), tm as u32 as u64);
                return join_host::complex::make_var(
                    varno,
                    resno as u64,
                    typid,
                    typmod,
                    u64::from(co),
                )
                .map(|v| v[0]);
            }
        }
    }
    join_host::mutate(n, ctx, 0, &[]).map(|v| v[0])
}
