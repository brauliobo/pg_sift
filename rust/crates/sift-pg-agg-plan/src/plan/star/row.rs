use crate::plan::abi::star::{
    SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY, SSC_F64, SSC_STR, star_period,
};
use crate::plan::consts::SSC_INT;
use core::ffi::c_int;
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, TIMESTAMPOID};
use sift_pg_agg_abi::plan_star::CSiftStarShape;
pub fn sift_star_int_width(typid: u32) -> u8 {
    match typid {
        BOOLOID => 1,
        INT2OID => 2,
        INT4OID | DATEOID => 4,
        _ => 8,
    }
}
pub fn sift_rs_star_cls_from_flags(native: bool, typbyval: bool, agg_cls: u32) -> u32 {
    if !native {
        return if typbyval { SSC_INT } else { SSC_STR };
    }
    match agg_cls {
        3 => SSC_F64,
        5 => SSC_STR,
        _ => SSC_INT,
    }
}
#[derive(Debug)]
pub struct SiftRsStarShapeBuildArgs {
    pub mode: u32,
    pub nkeys: c_int,
    pub null_safe: u32,
    pub npay: c_int,
    pub budget: u64,
    pub has_on: bool,
    pub sparse: bool,
    pub span: f64,
    pub plan_rows: f64,
    pub ftype: *const u32,
    pub ktype: *const u32,
    pub kcls: *const u32,
    pub ptype: *const u32,
    pub pcls: *const u32,
    pub sh_out: *mut CSiftStarShape,
}
pub unsafe fn sift_rs_star_shape_build(
    SiftRsStarShapeBuildArgs {
        mode,
        nkeys,
        null_safe,
        npay,
        budget,
        has_on,
        sparse,
        span,
        plan_rows,
        ftype,
        ktype,
        kcls,
        ptype,
        pcls,
        sh_out,
    }: SiftRsStarShapeBuildArgs,
) {
    unsafe {
        let mut sh = CSiftStarShape {
            mode,
            nkeys,
            null_safe,
            date_to_ts_mask: 0,
            dim_date_to_ts_mask: 0,
            kcls: [0; SIFT_STAR_MAX_KEYS],
            npay,
            pcls: [0; SIFT_STAR_MAX_PAY],
            pwidth: [0; SIFT_STAR_MAX_PAY],
            on: has_on,
            lo_inc: true,
            hi_inc: true,
            sparse,
            dense_span: 0,
            est_rows: 0,
            budget,
        };
        if !sparse && span > 0.0 && span <= f64::from(u32::MAX / 2) {
            sh.dense_span = span as u32;
        }
        if plan_rows > 0.0 {
            sh.est_rows = plan_rows.min(f64::from(u32::MAX)) as u32;
        }
        let is_per = star_period(mode);
        for k in 0..(nkeys as usize) {
            let ft = *ftype.add(k);
            let kt = *ktype.add(k);
            sh.kcls[k] = if is_per { SSC_INT } else { *kcls.add(k) };
            if !is_per && ft == DATEOID && kt == TIMESTAMPOID {
                sh.date_to_ts_mask |= 1u32 << k;
            }
            if !is_per && ft == TIMESTAMPOID && kt == DATEOID {
                sh.dim_date_to_ts_mask |= 1u32 << k;
            }
        }
        for c in 0..(npay as usize) {
            sh.pcls[c] = *pcls.add(c);
            sh.pwidth[c] = sift_star_int_width(*ptype.add(c));
        }
        *sh_out = sh;
    }
}
#[derive(Debug)]
pub struct SiftRsStarNormPeriodArgs<'a0, 'a1> {
    pub lo_inf: bool,
    pub lo_inc: bool,
    pub lo_val: i64,
    pub hi_inf: bool,
    pub hi_inc: bool,
    pub hi_val: i64,
    pub lo_out: &'a0 mut i64,
    pub hi_out: &'a1 mut i64,
}
pub fn sift_rs_star_norm_period(
    SiftRsStarNormPeriodArgs {
        lo_inf,
        lo_inc,
        lo_val,
        hi_inf,
        hi_inc,
        hi_val,
        lo_out,
        hi_out,
    }: SiftRsStarNormPeriodArgs<'_, '_>,
) -> bool {
    let mut lo = if lo_inf { i64::MIN } else { lo_val };
    let mut hi = if hi_inf { i64::MAX } else { hi_val };
    if (!lo_inf && !lo_inc && lo == i64::MAX) || (!hi_inf && !hi_inc && hi == i64::MIN) {
        return false;
    }
    if !lo_inf && !lo_inc {
        lo += 1;
    }
    if !hi_inf && !hi_inc {
        hi -= 1;
    }
    *lo_out = lo;
    *hi_out = hi;
    lo <= hi
}
