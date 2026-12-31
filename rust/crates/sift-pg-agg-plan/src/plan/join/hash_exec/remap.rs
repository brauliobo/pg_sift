use crate::plan::consts::{INNER_VAR, OUTER_VAR};
use crate::plan::host::join as join_host;
use crate::plan::join::pg::{ExprCbHeader, ExprMutate, pg_node_tag, pg_var_info};
use crate::plan::join::search::exports::child_resno;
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
        Self { hdr: ExprCbHeader::for_mutate::<Self>(), otlist, itlist, only_inner }
    }
}
impl ExprMutate for JoinRemap {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        if n == 0 {
            return Ok(0);
        }
        if pg_node_tag(crate::pg::node_ptr(n))? == 1 {
            let (_, _, ty, _, tm, co, _) = pg_var_info(crate::pg::node_ptr(n))?;
            let sides = [(OUTER_VAR, if self.only_inner { 0 } else { self.otlist }), (INNER_VAR, self.itlist)];
            for (varno, tlist) in sides.into_iter().filter(|side| side.1 != 0) {
                let resno = child_resno(tlist, n)?;
                if resno > 0 {
                    let (varno, typid, typmod) = (u64::from(varno), u64::from(ty), tm as u32 as u64);
                    return join_host::complex::make_var(varno, resno as u64, typid, typmod, u64::from(co))
                        .map(|v| v[0]);
                }
            }
        }
        join_host::mutate(n, core::ptr::from_mut(self).cast(), 0, &[]).map(|v| v[0])
    }
}
