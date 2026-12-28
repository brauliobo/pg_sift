use super::*;
use crate::hooks::pg_fields;
use sift_pg_core::sys::crt::host_cb as native_ast;
impl IleLatHost {
    pub(super) fn pack_side(
        &self,
        inner: *mut sift_abi::PgNode,
        outer: *mut sift_abi::PgNode,
        icoll: u32,
    ) -> Result<(LatSideIr, *const sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
        let key = native::plain_var_ptr(inner as *mut _)?;
        let r = lat_levels_of_impl(outer)?;
        let vol = native_ast::volatile(outer.cast())? != 0;
        let (mut lok, mut agr) = (false, false);
        let mut probe: *mut sift_abi::PgNode = ptr::null_mut();
        let (kno, katt, kty) = if !key.is_null() {
            let vv = pg_fields::var_info(key.cast());
            (
                (vv & 0xffff) as u32,
                ((vv >> 16) & 0xffff) as i16,
                pg_fields::var_type(key.cast()) as u32,
            )
        } else {
            (0, 0, 0)
        };
        if !key.is_null()
            && kno == 1
            && katt > 0
            && (r.up1 || r.up2)
            && !r.local
            && !r.deeper
            && !(r.up2 && self.map.is_null())
            && !vol
        {
            let (p, ok) = lat_lift_columns_impl(outer, self.map)?;
            let pv = native::plain_var_ptr(p as *mut _)?;
            probe = if !pv.is_null() { pv } else { p };
            lok = ok;
            agr = ok
                && native::upper_bool(
                    19,
                    u64::from(expr_type(probe)?),
                    u64::from(kty),
                    u64::from(icoll),
                    0,
                    0,
                    0,
                    0,
                )?;
        }
        Ok((
            LatSideIr {
                inner_var: !key.is_null(),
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
            key.cast_const(),
            probe,
        ))
    }
    pub(super) fn used_dim(&self, probed: bool) -> &CSiftAggLateralDim {
        unsafe { &*(if probed { self.kld } else { self.ld }) }
    }
}
