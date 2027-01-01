use super::super::key_rels::Expr;
use super::*;
use crate::plan::bridge::ast_helpers::plain_var;
use crate::plan::join::search::exports::join_key_types_agree;
use sift_pg_core::sys::crt::host_cb as native_ast;
impl IleLatHost<'_> {
    pub(super) fn pack_side<'a>(
        &self,
        inner: Expr<'a>,
        outer: Expr<'a>,
        icoll: u32,
    ) -> Result<(LatSideIr, Expr<'a>, Expr<'a>), SiftError> {
        let key = inner.and_then(plain_var);
        let r = lat_levels_of_impl(outer)?;
        let vol = native_ast::volatile(outer.as_ptr().cast::<sift_abi::PgNode>())? != 0;
        let (mut lok, mut agr) = (false, false);
        let mut probe = None;
        let (kno, katt, kty) = key.map_or((0, 0, 0), |v| (v.varno() as u32, v.varattno(), v.vartype()));
        if key.is_some()
            && kno == 1
            && katt > 0
            && (r.up1 || r.up2)
            && !r.local
            && !r.deeper
            && !(r.up2 && self.map.is_none())
            && !vol
        {
            let (p, ok) = lat_lift_columns_impl(outer, self.map)?;
            probe = p.and_then(plain_var).map(PgRef::node).or(p);
            lok = ok;
            agr = ok && join_key_types_agree(expr_type(probe)?, kty, icoll)?;
        }
        Ok((
            LatSideIr {
                inner_var: key.is_some(),
                outer_local: r.local,
                outer_up1: r.up1,
                outer_up2: r.up2,
                outer_deeper: r.deeper,
                outer_vol: vol,
                lift_ok: lok,
                types_agree: agr,
                inner_varno: kno,
                inner_attno: katt,
            },
            key.map(PgRef::node),
            probe,
        ))
    }
    pub(super) fn used_dim(&self, probed: bool) -> &CSiftAggLateralDim {
        &self.dims[usize::from(probed)]
    }
}
