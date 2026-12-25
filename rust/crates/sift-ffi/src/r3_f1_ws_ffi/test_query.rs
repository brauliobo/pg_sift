//! `SIFT_TESTING` query parser and unit-scan SQL helpers
//! (replaces `src/col/f1/test/query.c` parsing/scan loops + `sift_test_col_pagg_fold` + `sift_test_col_zone_flags`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_UUID};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::{SiftColDictC, SiftColValueC};
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::ffi_guard;
use crate::flip2_f1::SiftCZoneC;
use crate::flip2_f1::ctest::SiftColPredC;
use crate::flip2_f1::pagg_read::sift_cpagg_meas_slot;
use crate::flip2_f1::pagg_types::SiftCHistDimC;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{sift_cpg_srf_put, sift_cpg_tid_datum, sift_host_pg_mcxt_reset};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::zone_prune::sift_rs_cseg_zone;
use crate::r3_f1_ws_ffi::abi::{SiftColSelC, SiftColUnitC, SiftColZoneC};
use crate::r3_f1_ws_ffi::pagg_unit::sift_rs_col_unit_hist;
use crate::r3_f1_ws_ffi::scan::SiftColGroupPredC;
use crate::r3_f1_ws_ffi::scan::filter::{
    sift_rs_col_filter_group, sift_rs_col_filter_points, sift_rs_col_filter_types,
    sift_rs_col_ovf_bits, sift_rs_col_vet,
};
use crate::r3_f1_ws_ffi::scan::point_scope::{sift_col_point_tids, sift_rs_col_point_next};
use crate::r3_f1_ws_ffi::scan::read::ops::sift_rs_col_tids;
use crate::r3_f1_ws_ffi::scan::source::ops::{sift_rs_col_next, sift_rs_col_sel_all};
use crate::r3_f1_ws_ffi::scan::unit::seg::{
    sift_col_unit_stored, sift_rs_col_unit_allvisible, sift_rs_col_zone,
};

const TEST_NOVET: c_int = 2;
const TEST_POINT_LAZY: c_int = 32;
const SIFT_COLZ_JNULL: u32 = 0x20;

/// Host callbacks from `col_f1_test_c.c` for PG datum parsing & holdoff check.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct QueryTestCbs {
    pub parse_special: unsafe extern "C" fn(
        def: *const SiftColDef,
        tok: *const c_char,
        val_out: *mut SiftColValueC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub value_lanes: unsafe extern "C" fn(def: *const SiftColDef) -> c_int,
    pub check_holdoff: unsafe extern "C" fn(after: bool, err: *mut SiftErrBuf) -> SiftStatus,
    pub dict_str_hash: unsafe extern "C" fn(dict: *const SiftColDictC, code: u32) -> u64,
}

fn qt_put<const N: usize>(
    rsi: *mut c_void,
    vals: [usize; N],
    nulls: [bool; N],
) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_cpg_srf_put(rsi, vals.as_ptr(), nulls.as_ptr(), eb) })
}

fn qt_put_tid(rsi: *mut c_void, blk: u32, off: u16, sb: i32) -> Result<(), SiftError> {
    let mut td = 0usize;
    host_try(|eb| unsafe { sift_cpg_tid_datum(blk, off, &mut td, eb) })?;
    qt_put(rsi, [td, sb as u32 as usize], [false, false])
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
        _ => Err(SiftError::InvalidParam {
            msg: format!("sift test: unknown operator \"{s}\""),
        }),
    }
}

fn parse_value_rs(
    def: &SiftColDef,
    tok: &str,
    mcxt: *mut HostMemCtx,
    cbs: &QueryTestCbs,
) -> Result<SiftColValueC, SiftError> {
    let mut v: SiftColValueC = unsafe { MaybeUninit::zeroed().assume_init() };
    let lanes = unsafe { (cbs.value_lanes)(def) };
    if lanes > 1 || (def.store == SIFT_COLS_STR && def.col_type == SIFT_COLT_UUID) {
        let mut cbuf = Vec::with_capacity(tok.len() + 1);
        cbuf.extend_from_slice(tok.as_bytes());
        cbuf.push(0);
        host_try(|eb| unsafe {
            (cbs.parse_special)(def, cbuf.as_ptr().cast::<c_char>(), &mut v, eb)
        })?;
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
            // SAFETY: allocates null-terminated string copy in `mcxt`.
            let dst = unsafe { host_alloc(mcxt, n + 1, 1, false) }.cast::<u8>();
            if n > 0 {
                unsafe { ptr::copy_nonoverlapping(tok.as_ptr(), dst, n) };
            }
            unsafe { *dst.add(n) = 0 };
            v.v = dst as usize;
            v.len = n as u32;
        }
    }
    Ok(v)
}

fn parse_pred_rs(
    sc: *const SiftColSchema,
    item: &str,
    mcxt: *mut HostMemCtx,
    cbs: &QueryTestCbs,
) -> Result<SiftColPredC, SiftError> {
    let Some((leaf_s, rest)) = item.split_once(':') else {
        return Err(SiftError::InvalidParam {
            msg: format!("sift test: bad predicate \"{item}\""),
        });
    };
    let (op_s, vals_opt) = match rest.split_once(':') {
        Some((o, vs)) => (o, Some(vs)),
        None => (rest, None),
    };
    let col = leaf_s.parse::<c_int>().unwrap_or(-1);
    let ncols = unsafe { (*sc).ncols };
    if col < 0 || col >= ncols {
        return Err(SiftError::InvalidParam {
            msg: format!("sift test: no leaf {col}"),
        });
    }
    let op = parse_op_str(op_s)?;
    let def = unsafe { &*(*sc).cols.add(col as usize) };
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
        let dst = unsafe { host_alloc(mcxt, bytes, 8, false) }.cast::<SiftColValueC>();
        unsafe { ptr::copy_nonoverlapping(vals_vec.as_ptr(), dst, vals_vec.len()) };
        (dst.cast_const(), vals_vec.len() as c_int)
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

/// Rust implementation of `parse_query` from `src/col/f1/test/query.c`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_parse_query(
    sc: *const SiftColSchema,
    text: *const c_char,
    mcxt: *mut HostMemCtx,
    cbs: *const QueryTestCbs,
    out_top: *mut *mut SiftColPredC,
    out_ntop: *mut c_int,
    out_grp: *mut *mut SiftColGroupPredC,
    out_ngrp: *mut c_int,
    out_gpreds: *mut *mut SiftColPredC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cb = unsafe { &*cbs };
        let s = unsafe { CStr::from_ptr(text) }.to_str().unwrap_or("");
        let mut all = Vec::new();
        let mut grpof = Vec::new();
        let mut neg = Vec::new();
        for item in s.split(';').filter(|x| !x.is_empty()) {
            if let Some(after_g) = item.strip_prefix('g') {
                let Some((head, rest)) = after_g.split_once(':') else {
                    return Err(SiftError::InvalidParam {
                        msg: format!("sift test: bad group predicate \"{item}\""),
                    });
                };
                let is_neg = head.contains('!');
                let gnum = head.trim_end_matches('!').parse::<c_int>().unwrap_or(0);
                grpof.push(gnum);
                neg.push(is_neg);
                all.push(parse_pred_rs(sc, rest, mcxt, cb)?);
            } else {
                grpof.push(-1);
                neg.push(false);
                all.push(parse_pred_rs(sc, item, mcxt, cb)?);
            }
        }
        let n = all.len().max(1);
        let top_dst = unsafe { host_alloc(mcxt, n * size_of::<SiftColPredC>(), 8, true) }
            .cast::<SiftColPredC>();
        let gp_dst = unsafe { host_alloc(mcxt, n * size_of::<SiftColPredC>(), 8, true) }
            .cast::<SiftColPredC>();
        let grp_dst = unsafe { host_alloc(mcxt, n * size_of::<SiftColGroupPredC>(), 8, true) }
            .cast::<SiftColGroupPredC>();
        let mut ntop = 0usize;
        for i in 0..all.len() {
            if grpof[i] < 0 {
                unsafe { *top_dst.add(ntop) = all[i] };
                ntop += 1;
            }
        }
        let mut ngrp = 0usize;
        let mut ng = 0usize;
        for i in 0..all.len() {
            if grpof[i] < 0 {
                continue;
            }
            let mut seen = false;
            for j in 0..ngrp {
                let gj = unsafe { &*grp_dst.add(j) };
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
                    unsafe { *gp_dst.add(ng) = all[k] };
                    ng += 1;
                }
            }
            unsafe {
                *grp_dst.add(ngrp) = SiftColGroupPredC {
                    group: grpof[i],
                    npreds: (ng - start) as c_int,
                    preds: gp_dst.add(start),
                    negate: neg[i],
                };
            }
            ngrp += 1;
        }
        unsafe {
            *out_top = top_dst;
            *out_ntop = ntop as c_int;
            *out_grp = grp_dst;
            *out_ngrp = ngrp as c_int;
            *out_gpreds = gp_dst;
        }
        Ok(())
    })
}

fn next_unit(
    src: *mut c_void,
    unit: &mut SiftColUnitC,
    cbs: &QueryTestCbs,
) -> Result<bool, SiftError> {
    host_try(|eb| unsafe { (cbs.check_holdoff)(false, eb) })?;
    let mut more = false;
    host_try(|eb| unsafe { sift_rs_col_next(src, unit, &mut more, eb) })?;
    host_try(|eb| unsafe { (cbs.check_holdoff)(true, eb) })?;
    Ok(more)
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
    host_try(|eb| unsafe { sift_rs_col_sel_all(unit, sel, eb) })?;
    let mut used = false;
    let mut ok = false;
    host_try(|eb| unsafe {
        sift_rs_col_filter_points(unit, top, ntop, sel, &mut used, &mut ok, eb)
    })?;
    if !ok {
        return Ok(false);
    }
    for g in 0..(ngrp.max(0) as usize) {
        let mut gok = false;
        host_try(|eb| unsafe { sift_rs_col_filter_group(unit, grp.add(g), sel, &mut gok, eb) })?;
        if !gok {
            return Ok(false);
        }
    }
    if (flags & TEST_NOVET) != 0 {
        return Ok(true);
    }
    let mut vok = false;
    host_try(|eb| unsafe { sift_rs_col_vet(unit, sel, &mut vok, eb) })?;
    Ok(vok)
}

/// Rust implementation of `sift_test_col_tids` scan loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_col_tids(
    rsi: *mut c_void,
    src: *mut c_void,
    top: *const SiftColPredC,
    ntop: c_int,
    grp: *const SiftColGroupPredC,
    ngrp: c_int,
    flags: c_int,
    sb_shift: u32,
    cbs: *const QueryTestCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cb = unsafe { &*cbs };
        let chunk = if (flags >> 8) != 0 {
            (flags >> 8) as u32
        } else {
            128
        };
        let mut n: u32 = 0;
        let keys = unsafe { sift_col_point_tids(src, &mut n) };
        let emit_keys = |ks: &[u64]| -> Result<(), SiftError> {
            for &k in ks {
                let blk = (k >> 16) as u32;
                let off = (k & 0xffff) as u16;
                qt_put_tid(rsi, blk, off, (blk >> sb_shift) as i32)?;
            }
            Ok(())
        };
        if n > 0 && !keys.is_null() {
            emit_keys(unsafe { core::slice::from_raw_parts(keys, n as usize) })?;
        }
        if (flags & TEST_POINT_LAZY) != 0 {
            let mut lazy = vec![0u64; chunk as usize];
            loop {
                let mut m: u32 = 0;
                host_try(|eb| unsafe {
                    sift_rs_col_point_next(src, lazy.as_mut_ptr(), chunk, &mut m, eb)
                })?;
                if m == 0 {
                    break;
                }
                emit_keys(&lazy[..m as usize])?;
            }
        }
        let mut unit: SiftColUnitC = unsafe { MaybeUninit::zeroed().assume_init() };
        while next_unit(src, &mut unit, cb)? {
            let mut sel: SiftColSelC = unsafe { MaybeUninit::zeroed().assume_init() };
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
            host_try(|eb| unsafe { sift_rs_col_tids(&unit, &sel, tids.as_mut_ptr(), eb) })?;
            for t in &tids {
                let blk = (u32::from(t.bi_hi) << 16) | u32::from(t.bi_lo);
                qt_put_tid(rsi, blk, t.ip_posid, unit.sb as i32)?;
            }
        }
        Ok(())
    })
}

/// Rust implementation of `sift_test_col_zones`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_col_zones(
    rsi: *mut c_void,
    src: *mut c_void,
    leaf: c_int,
    cbs: *const QueryTestCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cb = unsafe { &*cbs };
        let mut unit: SiftColUnitC = unsafe { MaybeUninit::zeroed().assume_init() };
        while next_unit(src, &mut unit, cb)? {
            let mut z: SiftColZoneC = unsafe { MaybeUninit::zeroed().assume_init() };
            host_try(|eb| unsafe { sift_rs_col_zone(&unit, leaf, &mut z, eb) })?;
            let mut exact = false;
            host_try(|eb| unsafe { sift_rs_col_unit_allvisible(&unit, &mut exact, eb) })?;
            qt_put(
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
    })
}

/// Rust implementation of `sift_test_col_types`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_col_types(
    rsi: *mut c_void,
    src: *mut c_void,
    ncols: c_int,
    leaf: c_int,
    tagmask: u32,
    deftag: c_int,
    mixed: bool,
    cbs: *const QueryTestCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if leaf < 0 || leaf >= ncols || !(0..32).contains(&deftag) {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "sift._test_col_types: leaf {leaf} is not a leaf of the index, or the tag {deftag} is not 0 to 31"
                ),
            });
        }
        let cb = unsafe { &*cbs };
        let mut unit: SiftColUnitC = unsafe { MaybeUninit::zeroed().assume_init() };
        while next_unit(src, &mut unit, cb)? {
            let mut sel: SiftColSelC = unsafe { MaybeUninit::zeroed().assume_init() };
            let nwords = crate::r3_f1_ws_ffi::abi::col_nwords(unit.nrows as usize);
            let mut ovf = vec![0u64; nwords.max(1)];
            let mut known = false;
            let mut dummy = false;
            host_try(|eb| unsafe { sift_rs_col_sel_all(&unit, &mut sel, eb) })?;
            host_try(|eb| unsafe {
                sift_rs_col_filter_types(
                    &unit,
                    leaf,
                    tagmask,
                    deftag as u8,
                    mixed,
                    &mut sel,
                    &mut known,
                    &mut dummy,
                    eb,
                )
            })?;
            host_try(|eb| unsafe {
                sift_rs_col_ovf_bits(&unit, leaf, ovf.as_mut_ptr(), &mut dummy, eb)
            })?;
            let novf: i64 = ovf
                .iter()
                .take(nwords)
                .map(|w| i64::from(w.count_ones()))
                .sum();
            qt_put(
                rsi,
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
    })
}

/// Rust implementation of `sift_test_col_pagg_fold` unit fold loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_col_pagg_fold(
    src: *mut c_void,
    sc: *const SiftColSchema,
    dim: c_int,
    meas: c_int,
    unitcx: *mut HostMemCtx,
    units_out: *mut i64,
    answered_out: *mut i64,
    ng_out: *mut i32,
    rows_out: *mut i64,
    total_out: *mut i64,
    cbs: *const QueryTestCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cb = unsafe { &*cbs };
        let is_str = unsafe { (*(*sc).cols.add(dim as usize)).store } == SIFT_COLS_STR;
        let mut grps: Vec<(u64, i64, i128)> = Vec::new();
        let (mut units, mut answered, mut rows) = (0i64, 0i64, 0i64);
        let mut total: i128 = 0;
        let mut unit: SiftColUnitC = unsafe { MaybeUninit::zeroed().assume_init() };
        while next_unit(src, &mut unit, cb)? {
            units += 1;
            host_try(|eb| unsafe { sift_host_pg_mcxt_reset(unitcx, eb) })?;
            let mut d: SiftCHistDimC = unsafe { MaybeUninit::zeroed().assume_init() };
            let mut dict: SiftColDictC = unsafe { MaybeUninit::zeroed().assume_init() };
            let mut ok = false;
            host_try(|eb| unsafe {
                sift_rs_col_unit_hist(
                    &unit,
                    dim,
                    unitcx,
                    ptr::null(),
                    &mut d,
                    &mut dict,
                    &mut ok,
                    eb,
                )
            })?;
            if !ok {
                continue;
            }
            answered += 1;
            let slot = if meas >= 0 {
                unsafe { sift_cpagg_meas_slot(&d, meas) }
            } else {
                -1
            };
            for g in 0..(d.ngroups as usize) {
                let id = if d.has_null && g == (d.ngroups as usize) - 1 {
                    u64::MAX
                } else if is_str {
                    let code = unsafe { *d.key.add(g) } as u32;
                    unsafe { (cb.dict_str_hash)(&dict, code) }
                } else {
                    (unsafe { *d.key.add(g) }) as u64
                };
                let cnt = i64::from(unsafe { *d.count.add(g) });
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
                        let sv = unsafe { *sp.add(g) };
                        let sv128 = (i128::from(sv.hi) << 64) | i128::from(sv.lo);
                        grps[idx].2 += sv128;
                        total += sv128;
                    }
                }
            }
        }
        unsafe {
            *units_out = units;
            *answered_out = answered;
            *ng_out = grps.len() as i32;
            *rows_out = rows;
            *total_out = total as i64;
        }
        Ok(())
    })
}

/// Rust implementation of `sift_test_col_zone_flags` loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_col_zone_flags(
    src: *mut c_void,
    ncols: c_int,
    units_out: *mut i64,
    jnull_out: *mut i64,
    cbs: *const QueryTestCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cb = unsafe { &*cbs };
        let (mut units, mut jnull) = (0i64, 0i64);
        let mut unit: SiftColUnitC = unsafe { MaybeUninit::zeroed().assume_init() };
        while next_unit(src, &mut unit, cb)? {
            let mut seg_p: *mut c_void = ptr::null_mut();
            let mut u: u32 = 0;
            if !unsafe { sift_col_unit_stored(&unit, &mut seg_p, &mut u) } {
                continue;
            }
            let seg = seg_p.cast::<SiftColSegmentC>();
            units += 1;
            let mut flagged = false;
            for col in 0..ncols {
                let mut z: SiftCZoneC = unsafe { MaybeUninit::zeroed().assume_init() };
                host_try(|eb| unsafe { sift_rs_cseg_zone(seg, col, u, &mut z, eb) })?;
                if (z.flags & SIFT_COLZ_JNULL) != 0 {
                    flagged = true;
                }
            }
            if flagged {
                jnull += 1;
            }
        }
        unsafe {
            *units_out = units;
            *jnull_out = jnull;
        }
        Ok(())
    })
}
