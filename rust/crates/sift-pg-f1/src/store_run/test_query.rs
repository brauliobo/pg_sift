use crate::abi::ws::{SiftColSelC, SiftColUnitC, SiftColZoneC};
use crate::col::pg_prim::sift_cpg_tid_datum;
use crate::common::host_out;
use crate::core::SiftCZoneC;
use crate::core::ctest::SiftColPredC;
use crate::pagg::read::sift_cpagg_meas_slot;
use crate::pagg::types::SiftCHistDimC;
use crate::pagg::unit::sift_rs_col_unit_hist;
use crate::pg::mcxt::host_mcxt_reset;
use crate::scan::SiftColGroupPredC;
use crate::scan::filter::{
    SiftRsColFilterTypesArgs, sift_rs_col_filter_group, sift_rs_col_filter_points,
    sift_rs_col_filter_types, sift_rs_col_ovf_bits, sift_rs_col_vet,
};
use crate::scan::point_scope::{sift_col_point_tids, sift_rs_col_point_next};
use crate::scan::read::ops::sift_rs_col_tids;
use crate::scan::source::ops::{sift_rs_col_next, sift_rs_col_sel_all};
use crate::scan::unit::seg::{sift_col_unit_stored, sift_rs_col_unit_allvisible, sift_rs_col_zone};
use crate::seg::zone_prune::sift_rs_cseg_zone;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::{SiftColDictC, SiftColValueC};
use crate::table::host_helpers::host_alloc;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_UUID};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
const TEST_NOVET: c_int = 2;
const TEST_POINT_LAZY: c_int = 32;
use crate::common::put_row;
use crate::consts::SIFT_COLZ_JNULL;
pub use sift_pg_col::host::types::QueryTestCbs;
fn qt_put_tid(rsi: *mut c_void, blk: u32, off: u16, sb: i32) -> Result<(), SiftError> {
    let td = host_out(0usize, |output, err| unsafe {
        sift_cpg_tid_datum(blk, off, output, err)
    })?;
    put_row(rsi.cast(), [td, sb as u32 as usize], [false, false])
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
        _ => Err(SiftError::invalid(format!(
            "sift test: unknown operator \"{s}\""
        ))),
    }
}
fn parse_value_rs(
    def: &SiftColDef,
    tok: &str,
    mcxt: *mut HostMemCtx,
    cbs: &QueryTestCbs,
) -> Result<SiftColValueC, SiftError> {
    unsafe {
        let mut v = SiftColValueC::default();
        let lanes = (cbs.value_lanes)(def);
        if lanes > 1 || (def.store == SIFT_COLS_STR && def.col_type == SIFT_COLT_UUID) {
            let mut cbuf = Vec::with_capacity(tok.len() + 1);
            cbuf.extend_from_slice(tok.as_bytes());
            cbuf.push(0);
            (sift_pg_base::host_result!((cbs.parse_special)(
                def,
                cbuf.as_ptr().cast::<c_char>(),
                &mut v
            )))?;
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
                let dst = (host_alloc(mcxt, n + 1, 1, false)).cast::<u8>();
                if n > 0 {
                    ptr::copy_nonoverlapping(tok.as_ptr(), dst, n);
                }
                *dst.add(n) = 0;
                v.v = dst as usize;
                v.len = n as u32;
            }
        }
        Ok(v)
    }
}
fn parse_pred_rs(
    sc: &SiftColSchema,
    item: &str,
    mcxt: *mut HostMemCtx,
    cbs: &QueryTestCbs,
) -> Result<SiftColPredC, SiftError> {
    unsafe {
        let Some((leaf_s, rest)) = item.split_once(':') else {
            return Err(SiftError::invalid(format!(
                "sift test: bad predicate \"{item}\""
            )));
        };
        let (op_s, vals_opt) = match rest.split_once(':') {
            Some((o, vs)) => (o, Some(vs)),
            None => (rest, None),
        };
        let col = leaf_s.parse::<c_int>().unwrap_or(-1);
        let ncols = sc.ncols;
        if col < 0 || col >= ncols {
            return Err(SiftError::invalid(format!("sift test: no leaf {col}")));
        }
        let op = parse_op_str(op_s)?;
        let def = &*sc.cols.add(col as usize);
        let mut vals_vec = Vec::new();
        if let Some(vs) = vals_opt {
            for tok in vs.split('|') {
                vals_vec.push(parse_value_rs(def, tok, mcxt, cbs)?);
            }
        }
        let (vals_ptr, nvals) = if vals_vec.is_empty() {
            (ptr::null(), 0)
        } else {
            let bytes = vals_vec.len() * size_of::<SiftColValueC>();
            let dst = host_alloc(mcxt, bytes, 8, false).cast::<SiftColValueC>();
            sift_pg_base::guard::write_slice(dst, vals_vec.as_ref());
            (dst.cast_const(), vals_vec.len() as i32)
        };
        Ok(SiftColPredC {
            col,
            op,
            nvals,
            vals: vals_ptr,
            collid: 0,
            exc_pass: false,
        })
    }
}
#[derive(Debug)]
pub struct SiftRsTestParseQueryArgs {
    pub sc: *const SiftColSchema,
    pub text: *const c_char,
    pub mcxt: *mut HostMemCtx,
    pub cbs: *const QueryTestCbs,
    pub out_top: *mut *mut SiftColPredC,
    pub out_ntop: *mut c_int,
    pub out_grp: *mut *mut SiftColGroupPredC,
    pub out_ngrp: *mut c_int,
    pub out_gpreds: *mut *mut SiftColPredC,
}
pub unsafe fn sift_rs_test_parse_query(
    SiftRsTestParseQueryArgs {
        sc,
        text,
        mcxt,
        cbs,
        out_top,
        out_ntop,
        out_grp,
        out_ngrp,
        out_gpreds,
    }: SiftRsTestParseQueryArgs,
) -> Result<(), SiftError> {
    unsafe {
        let cb = &*cbs;
        let s = CStr::from_ptr(text).to_str().unwrap_or("");
        let (mut all, mut grpof, mut neg) = (Vec::new(), Vec::new(), Vec::new());
        for item in s.split(';').filter(|x| !x.is_empty()) {
            if let Some(after_g) = item.strip_prefix('g') {
                let Some((head, rest)) = after_g.split_once(':') else {
                    return Err(SiftError::invalid(format!(
                        "sift test: bad group predicate \"{item}\""
                    )));
                };
                let is_neg = head.contains('!');
                let gnum = head.trim_end_matches('!').parse::<c_int>().unwrap_or(0);
                grpof.push(gnum);
                neg.push(is_neg);
                all.push(parse_pred_rs(&*(sc), rest, mcxt, cb)?);
            } else {
                grpof.push(-1);
                neg.push(false);
                all.push(parse_pred_rs(&*(sc), item, mcxt, cb)?);
            }
        }
        let n = all.len().max(1);
        let top_dst =
            (host_alloc(mcxt, n * size_of::<SiftColPredC>(), 8, true)).cast::<SiftColPredC>();
        let gp_dst =
            (host_alloc(mcxt, n * size_of::<SiftColPredC>(), 8, true)).cast::<SiftColPredC>();
        let grp_dst = (host_alloc(mcxt, n * size_of::<SiftColGroupPredC>(), 8, true))
            .cast::<SiftColGroupPredC>();
        let mut ntop = 0usize;
        for i in 0..all.len() {
            if grpof[i] < 0 {
                *top_dst.add(ntop) = all[i];
                ntop += 1;
            }
        }
        let (mut ngrp, mut ng) = (0usize, 0usize);
        for i in 0..all.len() {
            if grpof[i] < 0 {
                continue;
            }
            let mut seen = false;
            for gj in sift_pg_base::guard::opt_slice(grp_dst, ngrp) {
                if gj.group == grpof[i] && gj.negate == neg[i] {
                    seen = true;
                    break;
                }
            }
            if seen {
                continue;
            }
            let start = ng;
            for k in i..all.len() {
                if grpof[k] == grpof[i] && neg[k] == neg[i] {
                    *gp_dst.add(ng) = all[k];
                    ng += 1;
                }
            }
            *grp_dst.add(ngrp) = SiftColGroupPredC {
                group: grpof[i],
                npreds: (ng - start) as i32,
                preds: gp_dst.add(start),
                negate: neg[i],
            };
            ngrp += 1;
        }
        *out_top = top_dst;
        *out_ntop = ntop as i32;
        *out_grp = grp_dst;
        *out_ngrp = ngrp as i32;
        *out_gpreds = gp_dst;
        Ok(())
    }
}
fn next_unit(
    src: *mut crate::abi::src::SiftColSourceC,
    unit: &mut SiftColUnitC,
    cbs: &QueryTestCbs,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::host_result!((cbs.check_holdoff)(false))?;
        let more = host_out(false, |output, err| {
            sift_rs_col_next(src.cast(), unit, output, err)
        })?;
        sift_pg_base::host_result!((cbs.check_holdoff)(true))?;
        Ok(more)
    }
}
fn select_unit(
    unit: &SiftColUnitC,
    top: *const SiftColPredC,
    ntop: c_int,
    grp: *const SiftColGroupPredC,
    ngrp: c_int,
    flags: c_int,
    sel: &mut SiftColSelC,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_rs_col_sel_all(unit, sel))?;
        let mut used = false;
        let ok = host_out(false, |output, err| {
            sift_rs_col_filter_points(unit, top, ntop, sel, &mut used, output, err)
        })?;
        if !ok {
            return Ok(false);
        }
        for g in 0..(ngrp.max(0) as usize) {
            let gok = host_out(false, |output, err| {
                sift_rs_col_filter_group(unit, grp.add(g), sel, output, err)
            })?;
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
#[derive(Debug)]
pub struct SiftRsTestColTidsArgs {
    pub rsi: *mut c_void,
    pub src: *mut sift_abi::HostColSource,
    pub top: *const SiftColPredC,
    pub ntop: c_int,
    pub grp: *const SiftColGroupPredC,
    pub ngrp: c_int,
    pub flags: c_int,
    pub sb_shift: u32,
    pub cbs: *const QueryTestCbs,
}
pub unsafe fn sift_rs_test_col_tids(
    SiftRsTestColTidsArgs {
        rsi,
        src,
        top,
        ntop,
        grp,
        ngrp,
        flags,
        sb_shift,
        cbs,
    }: SiftRsTestColTidsArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cb = &*cbs;
        let chunk = if (flags >> 8) != 0 {
            (flags >> 8) as u32
        } else {
            128
        };
        let mut n = 0u32;
        let keys = sift_col_point_tids(src.cast(), &mut n);
        let emit_keys = |ks: &[u64]| -> Result<(), SiftError> {
            for &k in ks {
                let blk = (k >> 16) as u32;
                let off = (k & 0xffff) as u16;
                qt_put_tid(rsi, blk, off, (blk >> sb_shift) as i32)?;
            }
            Ok(())
        };
        if n > 0 && !keys.is_null() {
            emit_keys(core::slice::from_raw_parts(keys, n as usize))?;
        }
        if (flags & TEST_POINT_LAZY) != 0 {
            let mut lazy = vec![0u64; chunk as usize];
            loop {
                let m: u32 = sift_pg_base::guard::result_out(0, |output| {
                    sift_rs_col_point_next(src.cast(), lazy.as_mut_ptr(), chunk, output)
                })?;
                if m == 0 {
                    break;
                }
                emit_keys(&lazy[..m as usize])?;
            }
        }
        let mut unit = SiftColUnitC::default();
        while next_unit(src.cast(), &mut unit, cb)? {
            let mut sel = SiftColSelC::default();
            if !select_unit(&unit, top, ntop, grp, ngrp, flags, &mut sel)? {
                continue;
            }
            let mut tids = vec![
                CItemPointerData {
                    bi_hi: 0,
                    bi_lo: 0,
                    ip_posid: 0
                };
                sel.count as usize
            ];
            (sift_pg_base::host_result!(sift_rs_col_tids(&unit, &sel, tids.as_mut_ptr())))?;
            for t in &tids {
                let blk = (u32::from(t.bi_hi) << 16) | u32::from(t.bi_lo);
                qt_put_tid(rsi, blk, t.ip_posid, unit.sb as i32)?;
            }
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_test_col_zones(
    rsi: *mut c_void,
    src: *mut sift_abi::HostColSource,
    leaf: c_int,
    cbs: *const QueryTestCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let cb = &*cbs;
            let mut unit = SiftColUnitC::default();
            while next_unit(src.cast(), &mut unit, cb)? {
                let z: SiftColZoneC = host_out(FromZeros::new_zeroed(), |output, eb| {
                    sift_rs_col_zone(&unit, leaf, output, eb)
                })?;
                let exact = host_out(false, |output, err| {
                    sift_rs_col_unit_allvisible(&unit, output, &mut *err)
                })?;
                put_row(
                    rsi.cast(),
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
        };
        crate::guard::run_ffi(err, _f)
    }
}
#[derive(Debug)]
pub struct SiftRsTestColTypesArgs {
    pub rsi: *mut c_void,
    pub src: *mut sift_abi::HostColSource,
    pub ncols: c_int,
    pub leaf: c_int,
    pub tagmask: u32,
    pub deftag: c_int,
    pub mixed: bool,
    pub cbs: *const QueryTestCbs,
}
pub unsafe fn sift_rs_test_col_types(
    SiftRsTestColTypesArgs {
        rsi,
        src,
        ncols,
        leaf,
        tagmask,
        deftag,
        mixed,
        cbs,
    }: SiftRsTestColTypesArgs,
) -> Result<(), SiftError> {
    unsafe {
        if leaf < 0 || leaf >= ncols || !(0..32).contains(&deftag) {
            return Err(SiftError::invalid(format!(
                "sift._test_col_types: leaf {leaf} is not a leaf of the index, or the tag {deftag} is not 0 to 31"
            )));
        }
        let cb = &*cbs;
        let mut unit = SiftColUnitC::default();
        while next_unit(src.cast(), &mut unit, cb)? {
            let mut sel = SiftColSelC::default();
            let nwords = crate::abi::ws::col_nwords(unit.nrows as usize);
            let mut ovf = vec![0u64; nwords.max(1)];
            let (mut known, mut dummy) = (false, false);
            (sift_pg_base::host_result!(sift_rs_col_sel_all(&unit, &mut sel)))?;
            (sift_pg_base::guard::call_host(|__err| {
                sift_rs_col_filter_types(SiftRsColFilterTypesArgs {
                    unit: &unit,
                    col: leaf,
                    tagmask,
                    deftag: deftag as u8,
                    mixed,
                    sel: &mut sel,
                    known: &mut known,
                    out: &mut dummy,
                    err: __err,
                })
            }))?;
            (sift_pg_base::host_result!(sift_rs_col_ovf_bits(
                &unit,
                leaf,
                ovf.as_mut_ptr(),
                &mut dummy
            )))?;
            let novf: i64 = ovf
                .iter()
                .take(nwords)
                .map(|w| i64::from(w.count_ones()))
                .sum();
            put_row(
                rsi.cast(),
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
#[derive(Debug)]
pub struct SiftRsTestColPaggFoldArgs {
    pub src: *mut sift_abi::HostColSource,
    pub sc: *const SiftColSchema,
    pub dim: c_int,
    pub meas: c_int,
    pub unitcx: *mut HostMemCtx,
    pub units_out: *mut i64,
    pub answered_out: *mut i64,
    pub ng_out: *mut i32,
    pub rows_out: *mut i64,
    pub total_out: *mut i64,
    pub cbs: *const QueryTestCbs,
}
pub unsafe fn sift_rs_test_col_pagg_fold(
    SiftRsTestColPaggFoldArgs {
        src,
        sc,
        dim,
        meas,
        unitcx,
        units_out,
        answered_out,
        ng_out,
        rows_out,
        total_out,
        cbs,
    }: SiftRsTestColPaggFoldArgs,
) -> Result<(), SiftError> {
    unsafe {
        let cb = &*cbs;
        let is_str = (*(*sc).cols.add(dim as usize)).store == SIFT_COLS_STR;
        let mut grps: Vec<(u64, i64, i128)> = Vec::new();
        let (mut units, mut answered, mut rows) = (0i64, 0i64, 0i64);
        let mut total = 0i128;
        let mut unit = SiftColUnitC::default();
        while next_unit(src.cast(), &mut unit, cb)? {
            units += 1;
            host_mcxt_reset(unitcx)?;
            let mut d: SiftCHistDimC = FromZeros::new_zeroed();
            let mut dict: SiftColDictC = FromZeros::new_zeroed();
            let mut ok = false;
            (sift_rs_col_unit_hist(&unit, dim, unitcx, ptr::null(), &mut d, &mut dict, &mut ok))?;
            if !ok {
                continue;
            }
            answered += 1;
            let slot = if meas >= 0 {
                sift_cpagg_meas_slot(&d, meas)
            } else {
                -1
            };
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
        *units_out = units;
        *answered_out = answered;
        *ng_out = grps.len() as i32;
        *rows_out = rows;
        *total_out = total as i64;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_test_col_zone_flags(
    src: *mut sift_abi::HostColSource,
    ncols: c_int,
    units_out: *mut i64,
    jnull_out: *mut i64,
    cbs: *const QueryTestCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let cb = &*cbs;
            let (mut units, mut jnull) = (0i64, 0i64);
            let mut unit = SiftColUnitC::default();
            while next_unit(src.cast(), &mut unit, cb)? {
                let (mut seg_p, mut u) = (ptr::null_mut(), 0u32);
                if !(sift_col_unit_stored(&unit, &mut seg_p, &mut u)) {
                    continue;
                }
                let seg = seg_p;
                units += 1;
                let mut flagged = false;
                for col in 0..ncols {
                    let mut z = SiftCZoneC::default();
                    (sift_rs_cseg_zone(seg, col, u, &mut z))?;
                    if (z.flags & SIFT_COLZ_JNULL) != 0 {
                        flagged = true;
                    }
                }
                if flagged {
                    jnull += 1;
                }
            }
            *units_out = units;
            *jnull_out = jnull;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
