use super::*;

impl IleLatHost {
    pub(super) fn pack_side(
        &self,
        inner: *mut c_void,
        outer: *mut c_void,
        icoll: u32,
    ) -> Result<(LatSideIr, *const c_void, *mut c_void), SiftError> {
        let key = native::plain_var_ptr(inner as *mut _)?;
        let r = lat_levels_of_impl(outer)?;
        let vol = pg_op(8, ptr_u64(outer), 0, 0)? != 0;
        let (mut lok, mut agr) = (false, false);
        let mut probe: *mut c_void = ptr::null_mut();
        let (kno, katt, kty) = if !key.is_null() {
            let vv = pg_op(10, ptr_u64(key), 0, 0)?;
            (
                (vv & 0xffff) as u32,
                ((vv >> 16) & 0xffff) as i16,
                pg_op(10, ptr_u64(key), 0, 1)? as u32,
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
        // SAFETY: `ld` and `kld` point to live stack structs.
        unsafe { &*(if probed { self.kld } else { self.ld }) }
    }
}
