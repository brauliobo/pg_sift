//! Rust implementation of `agg_exec_inset_bounds.c` (`agg/inset/bounds_host.c`
//! and `agg/exists_raise.c`), backed by `sift_col_am::bounds_eval` and
//! `sift_agg_vexpr::exists_raise_ops`.

use super::native;
use crate::abi::consts::RTE_SUBQUERY;
use crate::ile::leaf;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_agg_exec::shared::fields;

use sift_abi::pg::{
    BTGREATER_STRATEGY_NUMBER, BTLESS_STRATEGY_NUMBER, DATEOID, FIRST_NORMAL_OID, INT2OID, INT4OID,
    INT8OID, INTERVALOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_col_am::bounds_eval::{BoundsHost, IRange};
use sift_host::SiftError;

use crate::guard::opt_slice;
use crate::hooks::{pg_bool, pg_i64, pg_op};
use crate::hooks::{
    sift_rs_date_apply_strat, sift_rs_date_or_ts_safe, sift_rs_date_pli_window,
    sift_rs_extract_date_field, sift_rs_int_narrow_by, sift_rs_int_op_parse, sift_rs_int_op_range,
    sift_rs_int_type_range, sift_rs_interval_day_bounds, sift_rs_parse_iso_date,
    sift_rs_trunc_unit_back_days, sift_rs_ts_apply_strat,
};
use crate::ile_pg_entry;

use crate::ile::pg::TAG_COERCE_VIA_IO;
use crate::ile::pg::TAG_CONST;
use crate::ile::pg::TAG_FUNCEXPR;
use crate::ile::pg::TAG_LIST;
use crate::ile::pg::TAG_OPEXPR;
use crate::ile::pg::TAG_SQL_VALUE_FUNC;
use crate::ile::pg::TAG_VAR;
use crate::ile::pg::cstr_ref;
use crate::ile::pg::expr_type;
use crate::ile::pg::list_append;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::node_tag;
use crate::ile::pg::pg_free;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::u64_ptr;

const F_DATERANGE_DATE_DATE: u32 = 3941;
const F_DATERANGE_DATE_DATE_TEXT: u32 = 3942;

pub fn append_and_quals_impl(
    mut q: *mut sift_abi::PgList,
    n: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    if n.is_null() {
        return Ok(q.cast());
    }
    if node_tag(n)? == TAG_LIST {
        for i in 0..list_len(n)? {
            q = append_and_quals_impl(q, list_nth(n, i)?)?.cast();
        }
        return Ok(q.cast());
    }
    if native::expression_bool(ptr_u64(n), 14, 0)? {
        let args = u64_ptr::<c_void>(pg_op(14, ptr_u64(n), 0, 1)?);
        for i in 0..list_len(args)? {
            q = append_and_quals_impl(q, list_nth(args, i)?)?.cast();
        }
        return Ok(q.cast());
    }
    Ok(list_append(q, n)?.cast())
}

pub unsafe extern "C" fn agg_append_and_quals(
    q: *mut sift_abi::PgList,
    n: *mut c_void,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), { append_and_quals_impl(q, n) })
}

pub fn const_iso_date_impl(n: *const c_void) -> Result<Option<(bool, i32)>, SiftError> {
    if n.is_null() || node_tag(n)? != TAG_CONST {
        return Ok(None);
    }
    let kv = pg_op(11, ptr_u64(n), 0, 0)?;
    let ctype = kv as u32;
    let isnull = (kv >> 32) != 0;
    if isnull {
        if ctype >= FIRST_NORMAL_OID {
            return Ok(None);
        }
        return Ok(Some((true, 0)));
    }
    if ctype != TEXTOID {
        return Ok(None);
    }
    let tw = native::literal_raw(n as *mut _, 7, 0)?;
    let mut out = 0i32;
    // SAFETY: `tw[0]` has `tw[1]` readable bytes from `DatumGetTextPP`.
    let ok = unsafe { sift_rs_parse_iso_date(u64_ptr(tw[0]), tw[1] as c_int, &mut out) };
    Ok(ok.then_some((false, out)))
}

pub unsafe fn agg_const_iso_date(n: *const c_void, out: *mut i32, is_null: *mut bool) -> bool {
    ile_pg_entry!(false, {
        let Some((nul, d)) = const_iso_date_impl(n)? else {
            return Ok(false);
        };
        // SAFETY: `out` and `is_null` are nullable or writable.
        unsafe {
            if !nul && !out.is_null() {
                *out = d;
            }
            sift_pg_base::guard::write_opt(is_null, nul);
        }
        Ok(true)
    })
}

fn same_date_var(n: u64, v: u64) -> Result<bool, SiftError> {
    if node_tag(u64_ptr(n))? != TAG_VAR {
        return Ok(false);
    }
    let a0 = pg_op(10, n, 0, 0)?;
    let v0 = pg_op(10, v, 0, 0)?;
    if (a0 & 0xffff_ffff_ffff) != (v0 & 0xffff_ffff_ffff) {
        return Ok(false);
    }
    if pg_op(10, n, 0, 1)? != pg_op(10, v, 0, 1)? {
        return Ok(false);
    }
    let an = leaf::nulling_rels(n)?;
    let vn = leaf::nulling_rels(v)?;
    native::expression_bool(an, 7, vn)
}

/// Extracts the `vatt`-th column `Const` from a `VALUES` row, returning `(consttype, isnull, node)`.
fn values_row_const(
    row: *mut sift_abi::PgList,
    vatt: i16,
) -> Result<Option<(u32, bool, *mut c_void)>, SiftError> {
    if i32::from(vatt) > list_len(row.cast())? {
        return Ok(None);
    }
    let c = list_nth(row.cast(), i32::from(vatt) - 1)?;
    if c.is_null() || node_tag(c)? != TAG_CONST {
        return Ok(None);
    }
    let kv = pg_op(11, ptr_u64(c), 0, 0)?;
    Ok(Some((kv as u32, (kv >> 32) != 0, c)))
}

fn date_operand_bounds(
    other: u64,
    rtable: u64,
) -> Result<Option<(i32, i32, bool, bool)>, SiftError> {
    match node_tag(u64_ptr(other))? {
        TAG_CONST => {
            let kv = pg_op(11, other, 0, 0)?;
            if (kv >> 32) != 0 || (kv as u32) != DATEOID {
                return Ok(None);
            }
            let dw = native::literal_raw(other as *mut _, 0, 0)?;
            let d = dw[0] as i64 as i32;
            let nb = dw[1] != 0;
            let ne = dw[2] != 0;
            if nb || ne {
                let v = if nb { i32::MIN } else { i32::MAX };
                return Ok(Some((v, v, nb, ne)));
            }
            Ok(Some((d, d, false, false)))
        }
        TAG_VAR if rtable != 0 => {
            let vv = pg_op(10, other, 0, 0)?;
            let vno = (vv & 0xffff) as i32;
            let vatt = ((vv >> 16) & 0xffff) as i16;
            let vlup = ((vv >> 32) & 0xffff) as u32;
            if vlup != 0 || vno < 1 || vno > list_len(u64_ptr(rtable))? || vatt < 1 {
                return Ok(None);
            }
            let rte = list_nth(u64_ptr(rtable), vno - 1)?;
            let rw = fields::rte(ptr_u64(rte));
            let vlists = u64_ptr::<c_void>(rw[5]);
            if rw[0] != RTE_VALUES || vlists.is_null() {
                return Ok(None);
            }
            let mut dlo = i32::MAX;
            let mut dhi = i32::MIN;
            let mut any = false;
            let mut has_nb = false;
            let mut has_ne = false;
            for r in 0..list_len(vlists)? {
                let Some((ty, isnull, c)) = values_row_const(list_nth(vlists, r)?.cast(), vatt)?
                else {
                    return Ok(None);
                };
                if ty != DATEOID {
                    return Ok(None);
                }
                if isnull {
                    continue;
                }
                let dw = native::literal_raw(c as *mut _, 0, 0)?;
                let d = dw[0] as i64 as i32;
                if dw[1] != 0 || dw[2] != 0 {
                    has_nb |= dw[1] != 0;
                    has_ne |= dw[2] != 0;
                    continue;
                }
                dlo = dlo.min(d);
                dhi = dhi.max(d);
                any = true;
            }
            if !(any || has_nb || has_ne) {
                return Ok(None);
            }
            Ok(Some((
                if has_nb { i32::MIN } else { dlo },
                if has_ne { i32::MAX } else { dhi },
                has_nb,
                has_ne,
            )))
        }
        _ => Ok(None),
    }
}

fn cte_values_rows(v: u64, rtable: u64, queries: u64) -> Result<Option<(u64, i32)>, SiftError> {
    let mut vv = pg_op(10, v, 0, 0)?;
    let vno = (vv & 0xffff) as i32;
    let mut vatt = ((vv >> 16) & 0xffff) as i16;
    let vlup = ((vv >> 32) & 0xffff) as u32;
    if vlup != 0 || vno < 1 || vno > list_len(u64_ptr(rtable))? {
        return Ok(None);
    }
    let rte = list_nth(u64_ptr(rtable), vno - 1)?;
    let rw = fields::rte(ptr_u64(rte));
    let rkind = rw[0];
    let self_ref = (rw[2] & 2) != 0;
    let cte_up = rw[7] as i32;
    let qlen = list_len(u64_ptr(queries))?;
    if rkind == RTE_CTE && !self_ref && queries != 0 && cte_up < qlen {
        let owner = list_nth(u64_ptr(queries), qlen - 1 - cte_up)?;
        let cte_list = u64_ptr::<c_void>(fields::query(ptr_u64(owner))[0]);
        let want_name = cstr_ref(u64_ptr(rw[6]));
        for i in 0..list_len(cte_list)? {
            let cte = list_nth(cte_list, i)?;
            let cw = fields::cte(ptr_u64(cte));
            if cstr_ref(u64_ptr(cw[0])) == want_name
                && cw[1] == 0
                && node_tag(u64_ptr(cw[2]))? == 17
            {
                let mut q = u64_ptr::<c_void>(cw[2]);
                while !q.is_null() {
                    let qw = fields::query(ptr_u64(q));
                    let is_sel = (qw[7] & 16) != 0;
                    if !is_sel || qw[4] != 0 || list_len(u64_ptr(qw[1]))? != 1 {
                        break;
                    }
                    let inner = list_nth(u64_ptr(qw[1]), 0)?;
                    let irw = fields::rte(ptr_u64(inner));
                    let tlist = pg_op(21, ptr_u64(q), 0, 1)?;
                    let te = native::expression_ptr(tlist, 15, i64::from(vatt) as u64)?;
                    if (irw[0] != u64::from(RTE_SUBQUERY) && irw[0] != RTE_VALUES) || te.is_null() {
                        return Ok(None);
                    }
                    let te_expr = pg_op(18, ptr_u64(te), 0, 0)?;
                    if node_tag(u64_ptr(te_expr))? != TAG_VAR {
                        return Ok(None);
                    }
                    vv = pg_op(10, te_expr, 0, 0)?;
                    if ((vv >> 32) & 0xffff) != 0 {
                        return Ok(None);
                    }
                    vatt = ((vv >> 16) & 0xffff) as i16;
                    if irw[0] == RTE_VALUES {
                        return Ok(Some((irw[5], i32::from(vatt))));
                    }
                    q = u64_ptr(pg_op(22, ptr_u64(inner), 0, 3)?);
                }
                return Ok(None);
            }
        }
    }
    if rkind == RTE_VALUES {
        return Ok(Some((rw[5], i32::from(vatt))));
    }
    Ok(None)
}

fn range_date_bounds(e: u64) -> Result<Option<(i32, i32, bool)>, SiftError> {
    if e == 0 {
        return Ok(None);
    }
    if node_tag(u64_ptr(e))? == TAG_CONST && (pg_op(11, e, 0, 0)? >> 32) == 0 {
        let w = native::literal_raw(e as *mut _, 6, u64::from(DATEOID))?;
        if w[0] != 0 {
            let fl = w[1];
            if (fl & 1) != 0 {
                return Ok(Some((1, 0, true)));
            }
            if (fl & 2) != 0 || (fl & 32) != 0 {
                return Ok(None);
            }
            let lo_v = w[2] as i32;
            let lo_inc = (fl & 4) != 0;
            let lo = lo_v + i32::from(!lo_inc && lo_v < i32::MAX);
            let has_hi = (fl & 8) == 0 && (fl & 64) == 0;
            let hi = if has_hi {
                let hi_v = w[3] as i32;
                let hi_inc = (fl & 16) != 0;
                hi_v - i32::from(!hi_inc && hi_v > i32::MIN)
            } else {
                0
            };
            return Ok(Some((lo, hi, has_hi)));
        }
    }
    if node_tag(u64_ptr(e))? == TAG_FUNCEXPR {
        let fid = pg_op(13, e, 0, 0)? as u32;
        let args = u64_ptr::<c_void>(pg_op(13, e, 0, 1)?);
        if (fid == F_DATERANGE_DATE_DATE || fid == F_DATERANGE_DATE_DATE_TEXT)
            && list_len(args)? >= 2
        {
            let cl = list_nth(args, 0)?;
            let ch = list_nth(args, 1)?;
            if node_tag(cl)? == TAG_CONST && node_tag(ch)? == TAG_CONST {
                let kl = pg_op(11, ptr_u64(cl), 0, 0)?;
                let kh = pg_op(11, ptr_u64(ch), 0, 0)?;
                if (kl >> 32) == 0 && (kh >> 32) == 0 {
                    let dl = native::literal_raw(cl as *mut _, 0, 0)?;
                    let dh = native::literal_raw(ch as *mut _, 0, 0)?;
                    if dl[1] == 0 && dl[2] == 0 && dh[1] == 0 && dh[2] == 0 {
                        return Ok(Some((dl[0] as i64 as i32, dh[0] as i64 as i32, true)));
                    }
                }
            }
        }
    }
    Ok(None)
}

#[derive(Debug)]
pub struct IleBoundsHost {
    min_d: i32,
    max_date_d: i32,
    max_ts_d: i32,
}

impl IleBoundsHost {
    pub fn new() -> Result<Self, SiftError> {
        let w = native::time_limits_raw()?;
        Ok(Self {
            min_d: w[0] as i64 as i32,
            max_date_d: w[1] as i64 as i32,
            max_ts_d: w[2] as i64 as i32,
        })
    }
}

impl BoundsHost for IleBoundsHost {
    fn date_limits(&self) -> (i32, i32, i32) {
        (self.min_d, self.max_date_d, self.max_ts_d)
    }
    fn node_tag(&self, n: u64) -> Result<u64, SiftError> {
        pg_op(9, n, 0, 0)
    }
    fn peel(&self, n: u64) -> Result<u64, SiftError> {
        pg_op(5, n, 0, 0)
    }
    fn list_len(&self, l: u64) -> Result<usize, SiftError> {
        Ok(pg_op(1, l, 0, 0)? as usize)
    }
    fn list_nth(&self, l: u64, i: usize) -> Result<u64, SiftError> {
        pg_op(2, l, 0, i as i64)
    }
    fn equal(&self, a: u64, b: u64) -> Result<bool, SiftError> {
        pg_bool(3, a, b, 0)
    }
    fn expr_type(&self, e: u64) -> Result<u32, SiftError> {
        Ok(pg_op(6, e, 0, 0)? as u32)
    }
    fn contain_volatile(&self, n: u64) -> Result<bool, SiftError> {
        pg_bool(8, n, 0, 0)
    }
    fn op_info(&self, op: u64) -> Result<(u32, u64, u32), SiftError> {
        Ok((
            (pg_op(12, op, 0, 0)? & 0xffff_ffff) as u32,
            pg_op(12, op, 0, 1)?,
            pg_op(12, op, 0, 3)? as u32,
        ))
    }
    fn func_info(&self, f: u64) -> Result<(u32, u64), SiftError> {
        Ok((
            (pg_op(13, f, 0, 0)? & 0xffff_ffff) as u32,
            pg_op(13, f, 0, 1)?,
        ))
    }
    fn const_info(&self, c: u64) -> Result<(u32, bool, i64), SiftError> {
        let p = pg_op(11, c, 0, 0)?;
        let ty = p as u32;
        let isnull = (p >> 32) != 0;
        let iv = if !isnull && matches!(ty, INT2OID | INT4OID | INT8OID) {
            pg_i64(11, c, 0, 1)?
        } else {
            0
        };
        Ok((ty, isnull, iv))
    }
    fn var_info(&self, v: u64) -> Result<(u16, i16, u16, u32), SiftError> {
        let p = pg_op(10, v, 0, 0)?;
        Ok((
            (p & 0xffff) as u16,
            ((p >> 16) & 0xffff) as i16,
            ((p >> 32) & 0xffff) as u16,
            pg_op(10, v, 0, 1)? as u32,
        ))
    }
    fn case_info(&self, ce: u64) -> Result<(u64, u64), SiftError> {
        Ok((pg_op(17, ce, 0, 1)?, pg_op(17, ce, 0, 2)?))
    }
    fn casewhen_result(&self, cw: u64) -> Result<u64, SiftError> {
        pg_op(17, cw, 0, 5)
    }
    fn bool_info(&self, b: u64) -> Result<(u64, u64), SiftError> {
        Ok((pg_op(14, b, 0, 0)?, pg_op(14, b, 0, 1)?))
    }
    fn saop_info(&self, sa: u64) -> Result<(u32, bool, u64), SiftError> {
        let p = pg_op(27, sa, 0, 0)?;
        Ok((p as u32, (p >> 32) != 0, pg_op(27, sa, 0, 1)?))
    }
    fn int_op_parse_fid(&self, fid: u32) -> Result<(i64, i32), SiftError> {
        let nm = native::funcname_ptr(u64::from(fid))?.cast::<c_char>();
        if nm.is_null() {
            return Ok((0, 0));
        }
        let mut op = 0i32;
        // SAFETY: `nm` is a valid palloc'd C string from `get_func_name`.
        let max = unsafe { sift_rs_int_op_parse(nm, &mut op) };
        pg_free(nm.cast())?;
        Ok((max, op))
    }
    fn int_op_parse_name(&self, name: &str) -> (i64, i32) {
        let mut buf = name.as_bytes().to_vec();
        buf.push(0);
        let mut op = 0i32;
        // SAFETY: `buf` is NUL-terminated.
        let max = unsafe { sift_rs_int_op_parse(buf.as_ptr().cast(), &mut op) };
        (max, op)
    }
    fn int_op_range(&self, op: i32, a: IRange, b: IRange, same_nv: bool) -> Option<IRange> {
        let (mut lo, mut hi) = (0i64, 0i64);
        // SAFETY: stack pointers are valid.
        unsafe { sift_rs_int_op_range(op, a.lo, a.hi, b.lo, b.hi, same_nv, &mut lo, &mut hi) }
            .then_some(IRange { lo, hi })
    }
    fn int_type_range(&self, oid: u32) -> Option<IRange> {
        let (mut lo, mut hi) = (0i64, 0i64);
        // SAFETY: stack pointers are valid.
        unsafe { sift_rs_int_type_range(oid, &mut lo, &mut hi) }.then_some(IRange { lo, hi })
    }
    fn int_narrow_by(&self, op: i32, right: bool, b: IRange, r: &mut IRange) {
        // SAFETY: stack pointers are valid.
        unsafe { sift_rs_int_narrow_by(op, right, b.lo, b.hi, &mut r.lo, &mut r.hi) };
    }
    fn date_apply_strat(
        &self,
        strat: i32,
        blo: i32,
        bhi: i32,
        nb: bool,
        ne: bool,
        no_lo_inf: &mut bool,
        no_hi_inf: &mut bool,
        dlo: &mut i32,
        dhi: &mut i32,
    ) {
        // SAFETY: stack references are valid.
        unsafe {
            sift_rs_date_apply_strat(strat, blo, bhi, nb, ne, no_lo_inf, no_hi_inf, dlo, dhi);
        }
    }
    fn ts_apply_strat(
        &self,
        strat: i32,
        ts: i64,
        no_lo_inf: &mut bool,
        no_hi_inf: &mut bool,
        vlo: &mut i64,
        vhi: &mut i64,
    ) {
        // SAFETY: stack references are valid.
        unsafe { sift_rs_ts_apply_strat(strat, ts, no_lo_inf, no_hi_inf, vlo, vhi) };
    }
    fn date_or_ts_safe(&self, typid: u32, val: i64, check_hi: bool) -> bool {
        sift_rs_date_or_ts_safe(typid, val, check_hi)
    }
    fn date_pli_window(&self, is_mii: bool, delta: i32) -> Option<(i32, i32)> {
        let (mut lo, mut hi) = (0i32, 0i32);
        // SAFETY: stack pointers are valid.
        unsafe { sift_rs_date_pli_window(is_mii, delta, &mut lo, &mut hi) }.then_some((lo, hi))
    }
    fn flatten_and_quals(&self, quals: u64) -> Result<Vec<u64>, SiftError> {
        if quals == 0 {
            return Ok(Vec::new());
        }
        let l = append_and_quals_impl(ptr::null_mut(), u64_ptr(quals))?;
        let n = list_len(l)?;
        let mut out = Vec::with_capacity(n.max(0) as usize);
        for i in 0..n {
            out.push(ptr_u64(list_nth(l, i)?));
        }
        Ok(out)
    }
    fn rte_values_int_range(&self, v: u64, rtable: u64) -> Result<Option<IRange>, SiftError> {
        let vv = pg_op(10, v, 0, 0)?;
        let vno = (vv & 0xffff) as i32;
        let vatt = ((vv >> 16) & 0xffff) as i16;
        if ((vv >> 32) & 0xffff) != 0 || vno < 1 || vno > list_len(u64_ptr(rtable))? || vatt < 1 {
            return Ok(None);
        }
        let rte = list_nth(u64_ptr(rtable), vno - 1)?;
        let rw = fields::rte(ptr_u64(rte));
        if rw[0] != RTE_VALUES {
            return Ok(None);
        }
        let vlists = u64_ptr::<c_void>(rw[5]);
        let (mut lo, mut hi) = (i64::MAX, i64::MIN);
        for r in 0..list_len(vlists)? {
            let Some((ty, isnull, k)) = values_row_const(list_nth(vlists, r)?.cast(), vatt)? else {
                return Ok(None);
            };
            if !matches!(ty, INT2OID | INT4OID | INT8OID) {
                return Ok(None);
            }
            if !isnull {
                let x = pg_i64(11, ptr_u64(k), 0, 1)?;
                lo = lo.min(x);
                hi = hi.max(x);
            }
        }
        Ok((lo <= hi).then_some(IRange { lo, hi }))
    }
    fn rte_func_call(&self, v: u64, rtable: u64) -> Result<Option<(u32, u64)>, SiftError> {
        let vv = pg_op(10, v, 0, 0)?;
        let vno = (vv & 0xffff) as i32;
        let vatt = ((vv >> 16) & 0xffff) as i16;
        if ((vv >> 32) & 0xffff) != 0 || vatt != 1 || vno < 1 || vno > list_len(u64_ptr(rtable))? {
            return Ok(None);
        }
        let rte = list_nth(u64_ptr(rtable), vno - 1)?;
        let rw = fields::rte(ptr_u64(rte));
        let fns = u64_ptr::<c_void>(rw[4]);
        if rw[0] != RTE_FUNCTION || list_len(fns)? != 1 {
            return Ok(None);
        }
        let fexpr = fields::range_function(ptr_u64(list_nth(fns, 0)?))[0] as *mut core::ffi::c_void;
        if node_tag(fexpr)? != TAG_FUNCEXPR {
            return Ok(None);
        }
        let f0 = pg_op(13, ptr_u64(fexpr), 0, 0)?;
        if (f0 >> 32) == 0 {
            return Ok(None);
        }
        Ok(Some((f0 as u32, pg_op(13, ptr_u64(fexpr), 0, 1)?)))
    }
    fn const_int_array_bounds(&self, sa: u64) -> Result<Option<IRange>, SiftError> {
        let args = u64_ptr::<c_void>(pg_op(27, sa, 0, 1)?);
        let k = list_nth(args, 1)?;
        let kv = pg_op(11, ptr_u64(k), 0, 0)?;
        if (kv >> 32) != 0 {
            return Ok(None);
        }
        let opno = pg_op(27, sa, 0, 0)? as u32;
        let raw_d = leaf::constant_value(ptr_u64(k))?;
        let aw = native::array_raw(raw_d)?;
        let arr = u64_ptr::<c_void>(aw[0]);
        let arr_t = expr_type(k)?;
        let et = pg_op(25, u64::from(arr_t), 0, 11)? as u32;
        if !matches!(et, INT2OID | INT4OID | INT8OID) {
            if aw[1] != 0 {
                pg_free(arr)?;
            }
            return Ok(None);
        }
        let fid = pg_op(12, sa, 0, 3).unwrap_or(0) as u32;
        let _ = fid;
        let op_fid = native::opcode_raw(u64::from(opno))?[0] as u32;
        if op_fid == 0 || op_fid >= FIRST_NORMAL_OID {
            if aw[1] != 0 {
                pg_free(arr)?;
            }
            return Ok(None);
        }
        let (max, code) = self.int_op_parse_fid(op_fid)?;
        if max == 0 || code != 12 {
            if aw[1] != 0 {
                pg_free(arr)?;
            }
            return Ok(None);
        }
        let dw = native::array_items_raw(arr as *mut _)?;
        let el = u64_ptr::<u64>(dw[0]);
        let nl = u64_ptr::<bool>(dw[1]);
        let cnt = dw[2] as usize;
        let (mut lo, mut hi) = (i64::MAX, i64::MIN);
        // SAFETY: `el` and `nl` have length `cnt`.
        let (es, ns) = unsafe { (opt_slice(el, cnt), opt_slice(nl, cnt)) };
        for i in 0..cnt {
            if !ns[i] {
                let x = match et {
                    INT2OID => i64::from(es[i] as i16),
                    INT4OID => i64::from(es[i] as i32),
                    _ => es[i] as i64,
                };
                lo = lo.min(x);
                hi = hi.max(x);
            }
        }
        pg_free(el.cast())?;
        pg_free(nl.cast())?;
        if aw[1] != 0 {
            pg_free(arr)?;
        }
        Ok((lo <= hi).then_some(IRange { lo, hi }))
    }
    fn const_iso_date(&self, n: u64) -> Result<Option<(bool, i32)>, SiftError> {
        const_iso_date_impl(u64_ptr(n))
    }
    fn is_coerce_via_io_date(&self, n: u64) -> Result<Option<u64>, SiftError> {
        if n == 0 || node_tag(u64_ptr(n))? != TAG_COERCE_VIA_IO {
            return Ok(None);
        }
        let w = native::coercion_raw(n as *mut _)?;
        Ok((w[1] as u32 == DATEOID).then_some(w[0]))
    }
    fn const_date_info(&self, c: u64) -> Result<Option<(bool, bool, bool, i32)>, SiftError> {
        let kv = pg_op(11, c, 0, 0)?;
        if (kv >> 32) != 0 {
            return Ok(Some((true, false, false, 0)));
        }
        if (kv as u32) != DATEOID {
            return Ok(None);
        }
        let dw = native::literal_raw(c as *mut _, 0, 0)?;
        Ok(Some((false, dw[1] != 0, dw[2] != 0, dw[0] as i64 as i32)))
    }
    fn const_ts_info(&self, c: u64) -> Result<Option<(bool, bool, i64)>, SiftError> {
        let kv = pg_op(11, c, 0, 0)?;
        if (kv >> 32) != 0 {
            return Ok(Some((true, false, 0)));
        }
        if !matches!(kv as u32, TIMESTAMPOID | TIMESTAMPTZOID) {
            return Ok(None);
        }
        let tw = native::literal_raw(c as *mut _, 1, 0)?;
        Ok(Some((false, tw[1] != 0, tw[0] as i64)))
    }
    fn const_interval_days(&self, c: u64) -> Result<Option<(i64, i64)>, SiftError> {
        let kv = pg_op(11, c, 0, 0)?;
        if (kv as u32) != INTERVALOID {
            return Ok(None);
        }
        if (kv >> 32) != 0 {
            return Ok(Some((0, 0)));
        }
        let iw = native::literal_raw(c as *mut _, 2, 0)?;
        if iw[0] != 0 {
            return Ok(None);
        }
        let (mut lo, mut hi) = (0i64, 0i64);
        // SAFETY: stack out pointers are valid.
        let ok = unsafe {
            sift_rs_interval_day_bounds(
                iw[1] as i64 as i32,
                iw[2] as i64 as i32,
                iw[3] as i64,
                &mut lo,
                &mut hi,
            )
        };
        Ok(ok.then_some((lo, hi)))
    }
    fn trunc_unit_back_days(&self, c: u64) -> Result<i32, SiftError> {
        if c == 0 || node_tag(u64_ptr(c))? != TAG_CONST {
            return Ok(-1);
        }
        let kv = pg_op(11, c, 0, 0)?;
        if (kv >> 32) != 0 || (kv as u32) != TEXTOID {
            return Ok(-1);
        }
        let s = native::text_ptr(c as *mut _)?.cast::<c_char>();
        // SAFETY: `s` is a valid C string from `TextDatumGetCString`.
        let r = unsafe { sift_rs_trunc_unit_back_days(s) };
        pg_free(s.cast())?;
        Ok(r)
    }
    fn extract_date_field(&self, c: u64) -> Result<Option<(i64, i64, bool)>, SiftError> {
        let s = native::text_ptr(c as *mut _)?.cast::<c_char>();
        let (mut lo, mut hi, mut noi) = (0i64, 0i64, false);
        // SAFETY: `s` is a valid C string; out pointers are valid.
        let ok = unsafe { sift_rs_extract_date_field(s, &mut lo, &mut hi, &mut noi) };
        pg_free(s.cast())?;
        Ok(ok.then_some((lo, hi, noi)))
    }
    fn current_date_if_svf(&self, n: u64) -> Result<Option<i32>, SiftError> {
        if node_tag(u64_ptr(n))? == TAG_SQL_VALUE_FUNC
            && fields::current_date(n)[0] != 0
            && native::expression_bool(0, 6, 0)?
        {
            let w = native::literal_raw(core::ptr::null_mut(), 3, 0)?;
            if w[0] != 0 {
                return Ok(Some(w[1] as i64 as i32));
            }
        }
        Ok(None)
    }
    fn same_date_var(&self, a: u64, v: u64) -> Result<bool, SiftError> {
        same_date_var(a, v)
    }
    fn cmp_bound_other(&self, c: u64, v: u64, typid: u32) -> Result<Option<(i32, u64)>, SiftError> {
        if node_tag(u64_ptr(c))? != TAG_OPEXPR {
            return Ok(None);
        }
        let opno = pg_op(12, c, 0, 0)? as u32;
        let args = u64_ptr::<c_void>(pg_op(12, c, 0, 1)?);
        if list_len(args)? != 2 || opno >= FIRST_NORMAL_OID {
            return Ok(None);
        }
        let a0 = ptr_u64(list_nth(args, 0)?);
        let a1 = ptr_u64(list_nth(args, 1)?);
        let right = same_date_var(a1, v)?;
        if !right && !same_date_var(a0, v)? {
            return Ok(None);
        }
        let opf = native::type_cache_raw(u64::from(typid))?[0];
        let mut strat = if opf != 0 {
            pg_op(25, u64::from(opno), opf, 14)? as i32
        } else {
            0
        };
        if right && strat != 0 {
            strat = native::commute(strat as u64)? as i32;
        }
        if (BTLESS_STRATEGY_NUMBER..=BTGREATER_STRATEGY_NUMBER).contains(&strat) {
            Ok(Some((strat, if right { a0 } else { a1 })))
        } else {
            Ok(None)
        }
    }
    fn date_operand_bounds(
        &self,
        other: u64,
        rtable: u64,
    ) -> Result<Option<(i32, i32, bool, bool)>, SiftError> {
        date_operand_bounds(other, rtable)
    }
    fn cte_values_rows(
        &self,
        v: u64,
        rtable: u64,
        queries: u64,
    ) -> Result<Option<(u64, i32)>, SiftError> {
        cte_values_rows(v, rtable, queries)
    }
    fn range_date_bounds(&self, e: u64) -> Result<Option<(i32, i32, bool)>, SiftError> {
        range_date_bounds(e)
    }
    fn range_expr_safe(&self, e: u64, et: u32, check_hi: bool) -> Result<bool, SiftError> {
        if et == DATEOID {
            let Some((dlo, dhi, rhh)) = range_date_bounds(e)? else {
                return Ok(false);
            };
            return Ok((rhh && dlo > dhi)
                || (dlo >= -2_451_545 + 366_002
                    && (!check_hi || (rhh && dhi <= self.max_ts_d - 366_002))));
        }
        if node_tag(u64_ptr(e))? != TAG_CONST || (pg_op(11, e, 0, 0)? >> 32) != 0 {
            return Ok(false);
        }
        let w = native::literal_raw(e as *mut _, 6, u64::from(et))?;
        if w[0] == 0 {
            return Ok(false);
        }
        let fl = w[1];
        if (fl & 1) != 0 {
            return Ok(true);
        }
        Ok((fl & 2) == 0
            && sift_rs_date_or_ts_safe(et, w[2] as i64, check_hi)
            && (!check_hi || ((fl & 8) == 0 && sift_rs_date_or_ts_safe(et, w[3] as i64, true))))
    }
}

/* ---- Direct Rust C-ABI exports for int_bounds.h ---- */

pub use super::bounds_exists::*;
use crate::abi::consts::{RTE_CTE, RTE_FUNCTION, RTE_VALUES};
