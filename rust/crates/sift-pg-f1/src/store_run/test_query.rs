use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{SiftColSelC, SiftColUnitC, SiftColZoneC};
use crate::col::pg_prim::sift_cpg_tid_datum;
use crate::common::host_out;
use crate::core::ctest::SiftColPredC;
use crate::pagg::read::sift_cpagg_meas_slot;
use crate::pagg::types::SiftCHistDimC;
use crate::pagg::unit::sift_rs_col_unit_hist;
use crate::pg::mcxt::host_mcxt_reset;
use crate::scan::SiftColGroupPredC;
use crate::scan::filter::{
    sift_rs_col_filter_group, sift_rs_col_filter_points, sift_rs_col_filter_types, sift_rs_col_ovf_bits,
    sift_rs_col_vet,
};
use crate::scan::point_scope::{sift_col_point_tids, sift_rs_col_point_next};
use crate::scan::read::ops::sift_rs_col_tids;
use crate::scan::source::ops::{sift_rs_col_next, sift_rs_col_sel_all};
use crate::scan::unit::seg::{sift_col_unit_stored, sift_rs_col_unit_allvisible, sift_rs_col_zone};
use crate::seg::segment::Segment;
use crate::seg::zone_prune::leaf_zone;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::{SiftColDictC, SiftColValueC};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostColSource;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_UUID};
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::ReturnSetInfo;
const TEST_NOVET: c_int = 2;
const TEST_POINT_LAZY: c_int = 32;
use crate::common::put_row;
use crate::consts::SIFT_COLZ_JNULL;
pub use sift_pg_col::host::types::QueryTestCbs;
fn qt_put_tid(rsi: PgRef<'_, ReturnSetInfo>, blk: u32, off: u16, sb: i32) -> Result<(), SiftError> {
    let td = host_out(0usize, |output, err| unsafe { sift_cpg_tid_datum(blk, off, output, err) })?;
    put_row(rsi.as_ptr(), [td, sb as u32 as usize], [false, false])
}
fn parse_op_str(s: &str) -> Result<c_int, SiftError> {
    match s {
        "eq" => Ok(1),
        "ne" => Ok(2),
        "lt" => Ok(3),
        "le" => Ok(4),
        "gt" => Ok(5),
        "ge" => Ok(6),
        "in" => Ok(7),
        "notin" => Ok(8),
        "null" => Ok(9),
        "notnull" => Ok(10),
        "prefix" => Ok(11),
        _ => Err(SiftError::invalid(format!("sift test: unknown operator \"{s}\""))),
    }
}
fn parse_value_rs(
    def: &SiftColDef,
    tok: &str,
    mcxt: McxtRef<'_>,
    cbs: &QueryTestCbs,
) -> Result<SiftColValueC, SiftError> {
    unsafe {
        let mut v = SiftColValueC::default();
        let lanes = (cbs.value_lanes)(def);
        if lanes > 1 || (def.store == SIFT_COLS_STR && def.col_type == SIFT_COLT_UUID) {
            let mut cbuf = Vec::with_capacity(tok.len() + 1);
            cbuf.extend_from_slice(tok.as_bytes());
            cbuf.push(0);
            (sift_pg_base::host_result!((cbs.parse_special)(def, cbuf.as_ptr().cast::<c_char>(), &mut v)))?;
            return Ok(v);
        }
        match def.store {
            SIFT_COLS_INT => {
                let n = tok.trim().parse::<i64>().unwrap_or(0);
                v.v = n as usize;
            }
            SIFT_COLS_F4 | SIFT_COLS_F8 => {
                let f = tok.trim().parse::<f64>().unwrap_or(0.0);
                v.v = f.to_bits() as usize;
            }
            _ => {
                let n = tok.len();
                let dst = mcxt.alloc_zeroed_slice::<u8>(n + 1)?;
                dst[..n].copy_from_slice(tok.as_bytes());
                v.v = dst.as_ptr() as usize;
                v.len = n as u32;
            }
        }
        Ok(v)
    }
}
fn parse_pred_rs(
    sc: &SiftColSchema,
    item: &str,
    mcxt: McxtRef<'_>,
    cbs: &QueryTestCbs,
) -> Result<SiftColPredC, SiftError> {
    let Some((leaf_s, rest)) = item.split_once(':') else {
        return Err(SiftError::invalid(format!("sift test: bad predicate \"{item}\"")));
    };
    let (op_s, vals_opt) = match rest.split_once(':') {
        Some((o, vs)) => (o, Some(vs)),
        None => (rest, None),
    };
    let col = leaf_s.parse::<c_int>().unwrap_or(-1);
    let ncols = sc.ncols_raw();
    if col < 0 || col >= ncols {
        return Err(SiftError::invalid(format!("sift test: no leaf {col}")));
    }
    let op = parse_op_str(op_s)?;
    let def = &sc.cols()[col as usize];
    let mut vals_vec = Vec::new();
    if let Some(vs) = vals_opt {
        for tok in vs.split('|') {
            vals_vec.push(parse_value_rs(def, tok, mcxt, cbs)?);
        }
    }
    let (vals_ptr, nvals) = if vals_vec.is_empty() {
        (ptr::null(), 0)
    } else {
        (mcxt.alloc_slice(&vals_vec)?.as_ptr(), vals_vec.len() as i32)
    };
    Ok(SiftColPredC { col, op, nvals, vals: vals_ptr, collid: 0, exc_pass: false })
}
#[derive(Debug)]
pub struct ParsedQuery<'a> {
    pub top: &'a mut [SiftColPredC],
    pub groups: &'a mut [SiftColGroupPredC],
    pub predicates: &'a [SiftColPredC],
}
pub fn sift_rs_test_parse_query<'a>(
    sc: &SiftColSchema,
    s: &str,
    mcxt: McxtRef<'a>,
    cb: &QueryTestCbs,
) -> Result<ParsedQuery<'a>, SiftError> {
    let mut top = Vec::new();
    let mut groups: Vec<(c_int, bool, Vec<SiftColPredC>)> = Vec::new();
    for item in s.split(';').filter(|x| !x.is_empty()) {
        let (id, negate, rest) = if let Some(after_g) = item.strip_prefix('g') {
            let Some((head, rest)) = after_g.split_once(':') else {
                return Err(SiftError::invalid(format!("sift test: bad group predicate \"{item}\"")));
            };
            (head.trim_end_matches('!').parse::<c_int>().unwrap_or(0), head.contains('!'), rest)
        } else {
            (-1, false, item)
        };
        let pred = parse_pred_rs(sc, rest, mcxt, cb)?;
        if id < 0 {
            top.push(pred);
        } else if let Some((_, _, list)) = groups.iter_mut().find(|(g, neg, _)| *g == id && *neg == negate) {
            list.push(pred);
        } else {
            groups.push((id, negate, vec![pred]));
        }
    }
    let mut flat = Vec::new();
    let mut desc = Vec::new();
    for (group, negate, preds) in groups {
        desc.push(SiftColGroupPredC { group, negate, npreds: preds.len() as i32, preds: ptr::null() });
        flat.extend(preds);
    }
    let predicates = mcxt.alloc_slice(&flat)?;
    let mut remaining = &predicates[..];
    for group in &mut desc {
        let (preds, rest) = remaining.split_at(group.npreds as usize);
        group.preds = preds.as_ptr();
        remaining = rest;
    }
    Ok(ParsedQuery { top: mcxt.alloc_slice(&top)?, groups: mcxt.alloc_slice(&desc)?, predicates })
}
fn next_unit(src: &mut SiftColSourceC, unit: &mut SiftColUnitC, cbs: &QueryTestCbs) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::host_result!((cbs.check_holdoff)(false))?;
        let more = host_out(false, |output, err| sift_rs_col_next(ptr::from_mut(src).cast(), unit, output, err))?;
        sift_pg_base::host_result!((cbs.check_holdoff)(true))?;
        Ok(more)
    }
}
fn select_unit(
    unit: &SiftColUnitC,
    top: &[SiftColPredC],
    grp: &[SiftColGroupPredC],
    flags: c_int,
    sel: &mut SiftColSelC,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_rs_col_sel_all(unit, sel))?;
        let mut used = false;
        let ok = host_out(false, |output, err| {
            sift_rs_col_filter_points(unit, top.as_ptr(), top.len() as c_int, sel, &mut used, output, err)
        })?;
        if !ok {
            return Ok(false);
        }
        for g in grp {
            let gok = host_out(false, |output, err| sift_rs_col_filter_group(unit, g, sel, output, err))?;
            if !gok {
                return Ok(false);
            }
        }
        if (flags & TEST_NOVET) != 0 {
            return Ok(true);
        }
        host_out(false, |output, err| sift_rs_col_vet(unit, sel, output, err))
    }
}
pub unsafe fn sift_rs_test_col_tids(
    rsi: PgRef<'_, ReturnSetInfo>,
    src: &mut SiftColSourceC,
    top: &[SiftColPredC],
    grp: &[SiftColGroupPredC],
    flags: c_int,
    sb_shift: u32,
    cb: &QueryTestCbs,
) -> Result<(), SiftError> {
    unsafe {
        let chunk = if (flags >> 8) != 0 { (flags >> 8) as u32 } else { 128 };
        let mut n = 0u32;
        let keys = sift_col_point_tids(src, &mut n);
        let emit_keys = |ks: &[u64]| -> Result<(), SiftError> {
            for &k in ks {
                let blk = (k >> 16) as u32;
                let off = (k & 0xffff) as u16;
                qt_put_tid(rsi, blk, off, (blk >> sb_shift) as i32)?;
            }
            Ok(())
        };
        if n > 0 && !keys.is_null() {
            emit_keys(crate::guard::opt_slice(keys, n as usize))?;
        }
        if (flags & TEST_POINT_LAZY) != 0 {
            let mut lazy = vec![0u64; chunk as usize];
            loop {
                let m: u32 = sift_pg_base::guard::result_out(0, |output| {
                    sift_rs_col_point_next(src, lazy.as_mut_ptr(), chunk, output)
                })?;
                if m == 0 {
                    break;
                }
                emit_keys(&lazy[..m as usize])?;
            }
        }
        let mut unit = SiftColUnitC::default();
        while next_unit(src, &mut unit, cb)? {
            let mut sel = SiftColSelC::default();
            if !select_unit(&unit, top, grp, flags, &mut sel)? {
                continue;
            }
            let mut tids = vec![CItemPointerData { bi_hi: 0, bi_lo: 0, ip_posid: 0 }; sel.count as usize];
            (sift_pg_base::host_result!(sift_rs_col_tids(&unit, &sel, tids.as_mut_ptr())))?;
            for t in &tids {
                let blk = (u32::from(t.bi_hi) << 16) | u32::from(t.bi_lo);
                qt_put_tid(rsi, blk, t.ip_posid, unit.sb as i32)?;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_test_col_zones(
    rsi: &mut ReturnSetInfo,
    src: &mut HostColSource,
    leaf: c_int,
    cb: &QueryTestCbs,
) -> Result<(), SiftError> {
    unsafe {
        let src = &mut *src.as_ptr().cast::<SiftColSourceC>();
        let mut unit = SiftColUnitC::default();
        while next_unit(src, &mut unit, cb)? {
            let z: SiftColZoneC =
                host_out(FromZeros::new_zeroed(), |output, eb| sift_rs_col_zone(&unit, leaf, output, eb))?;
            let exact = host_out(false, |output, err| sift_rs_col_unit_allvisible(&unit, output, &mut *err))?;
            put_row(
                rsi,
                [
                    unit.sb as usize,
                    usize::from(unit.in_wbuf),
                    unit.nrows as usize,
                    z.nvals as usize,
                    z.nnull as usize,
                    z.min as usize,
                    z.max as usize,
                    z.sum_i as usize,
                    usize::from(exact),
                ],
                [false; 9],
            )?;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_test_col_types(
    rsi: PgRef<'_, ReturnSetInfo>,
    src: &mut SiftColSourceC,
    ncols: c_int,
    leaf: c_int,
    tagmask: u32,
    deftag: c_int,
    mixed: bool,
    cb: &QueryTestCbs,
) -> Result<(), SiftError> {
    unsafe {
        if leaf < 0 || leaf >= ncols || !(0..32).contains(&deftag) {
            return Err(SiftError::invalid(format!(
                "sift._test_col_types: leaf {leaf} is not a leaf of the index, or the tag {deftag} is not 0 to 31"
            )));
        }
        let mut unit = SiftColUnitC::default();
        while next_unit(src, &mut unit, cb)? {
            let mut sel = SiftColSelC::default();
            let nwords = crate::abi::ws::col_nwords(unit.nrows as usize);
            let mut ovf = vec![0u64; nwords.max(1)];
            let (mut known, mut dummy) = (false, false);
            (sift_pg_base::host_result!(sift_rs_col_sel_all(&unit, &mut sel)))?;
            (sift_pg_base::guard::call_host(|__err| {
                sift_rs_col_filter_types(
                    &unit,
                    leaf,
                    tagmask,
                    deftag as u8,
                    mixed,
                    &mut sel,
                    &mut known,
                    &mut dummy,
                    __err,
                )
            }))?;
            (sift_pg_base::host_result!(sift_rs_col_ovf_bits(&unit, leaf, ovf.as_mut_ptr(), &mut dummy)))?;
            let novf: i64 = ovf.iter().take(nwords).map(|w| i64::from(w.count_ones())).sum();
            put_row(
                rsi.as_ptr(),
                [
                    unit.sb as usize,
                    usize::from(unit.in_wbuf),
                    unit.nrows as usize,
                    unit.nrows.min(sel.count) as usize,
                    usize::from(known),
                    novf as usize,
                ],
                [false; 6],
            )?;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_test_col_pagg_fold(
    src: &mut SiftColSourceC,
    sc: &SiftColSchema,
    dim: c_int,
    meas: c_int,
    unitcx: McxtRef<'_>,
    cb: &QueryTestCbs,
) -> Result<(i64, i64, i32, i64, i64), SiftError> {
    unsafe {
        let is_str = sc.cols()[dim as usize].store == SIFT_COLS_STR;
        let mut grps: Vec<(u64, i64, i128)> = Vec::new();
        let (mut units, mut answered, mut rows) = (0i64, 0i64, 0i64);
        let mut total = 0i128;
        let mut unit = SiftColUnitC::default();
        while next_unit(src, &mut unit, cb)? {
            units += 1;
            host_mcxt_reset(unitcx.as_ptr())?;
            let mut d: SiftCHistDimC = FromZeros::new_zeroed();
            let mut dict: SiftColDictC = FromZeros::new_zeroed();
            let mut ok = false;
            (sift_rs_col_unit_hist(&unit, dim, unitcx.as_ptr(), ptr::null(), &mut d, &mut dict, &mut ok))?;
            if !ok {
                continue;
            }
            answered += 1;
            let slot = if meas >= 0 { sift_cpagg_meas_slot(&d, meas) } else { -1 };
            for g in 0..(d.ngroups as usize) {
                let id = if d.has_null && g == (d.ngroups as usize) - 1 {
                    u64::MAX
                } else if is_str {
                    let code = (*d.key.add(g)) as u32;
                    (cb.dict_str_hash)(&dict, code)
                } else {
                    (*d.key.add(g)) as u64
                };
                let cnt = i64::from(*d.count.add(g));
                let idx = match grps.iter().position(|x| x.0 == id) {
                    Some(k) => k,
                    None => {
                        grps.push((id, 0, 0));
                        grps.len() - 1
                    }
                };
                grps[idx].1 += cnt;
                rows += cnt;
                if slot >= 0 {
                    let sp = d.sum[slot as usize];
                    if !sp.is_null() {
                        let sv = *sp.add(g);
                        let sv128 = (i128::from(sv.hi) << 64) | i128::from(sv.lo);
                        grps[idx].2 += sv128;
                        total += sv128;
                    }
                }
            }
        }
        Ok((units, answered, grps.len() as i32, rows, total as i64))
    }
}
pub unsafe fn sift_rs_test_col_zone_flags(
    src: &mut HostColSource,
    ncols: c_int,
    cb: &QueryTestCbs,
) -> Result<(i64, i64), SiftError> {
    unsafe {
        let src = &mut *src.as_ptr().cast::<SiftColSourceC>();
        let (mut units, mut jnull) = (0i64, 0i64);
        let mut unit = SiftColUnitC::default();
        while next_unit(src, &mut unit, cb)? {
            let (mut seg_p, mut u) = (ptr::null_mut(), 0u32);
            if !(sift_col_unit_stored(&unit, &mut seg_p, &mut u)) {
                continue;
            }
            let seg = seg_p;
            units += 1;
            let mut flagged = false;
            for col in 0..ncols {
                let z = leaf_zone(Segment::from_raw(seg), col, u)?;
                if (z.flags & SIFT_COLZ_JNULL) != 0 {
                    flagged = true;
                }
            }
            if flagged {
                jnull += 1;
            }
        }
        Ok((units, jnull))
    }
}
