//! Rust SRF orchestration for `sift.col_unit_agg` and `sift.col_unit_hist` (`f1_pg_pagg.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::col::{SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_STR};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftCDictC;
use crate::ffi_guard;
use crate::flip2_f1::pagg_read::sift_cpagg_meas_slot;
use crate::flip2_f1::pagg_types::{SiftCAggC, SiftCHistDimC};
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    sift_cpg_active_snap, sift_cpg_arg_cstr, sift_cpg_arg_isnull, sift_cpg_arg_oid,
    sift_cpg_col_open_index, sift_cpg_cstr_to_text, sift_cpg_ereport_msg, sift_cpg_f8_datum,
    sift_cpg_index_close, sift_cpg_mcxt_current, sift_cpg_rel_indrelid, sift_cpg_rel_name,
    sift_cpg_srf_init, sift_cpg_srf_put, sift_cpg_table_close, sift_cpg_table_open,
};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::dict_ffi::sift_rs_cseg_dict;
use crate::r3_f1_bm_ffi::seg::pagg::sift_rs_cseg_agg;
use crate::r3_f1_ws_ffi::abi::SiftColUnitC;
use crate::r3_f1_ws_ffi::pagg_unit::{sift_rs_pagg_seg_hist, sift_rs_pagg_unit_preagg_ok};
use crate::r3_f1_ws_ffi::scan::source::ops::{
    sift_rs_col_begin_zones, sift_rs_col_check_access, sift_rs_col_close, sift_rs_col_next,
    sift_rs_col_open,
};
use crate::r3_f1_ws_ffi::scan::unit::seg::sift_col_unit_stored;

const SIFT_CAGG_SUMSQ_OVF: u32 = 1;
const ACCESS_SHARE_I: c_int = 1;
const PG_ERROR: c_int = 21;

unsafe extern "C" {
    fn sift_cpg_pagg_index_info(
        index: *mut c_void,
        major_out: *mut u16,
        schema_out: *mut *const SiftColSchema,
        attnames_cb: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_pagg_attname(desc: *mut c_void, attno: i16) -> *const c_char;
}

/// Host callbacks for PG type formatting (`key_text`, `w128_numeric`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PaggSqlCbs {
    pub key_text: unsafe extern "C" fn(
        index: *mut c_void,
        def: *const SiftColDef,
        key: i64,
        out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub w128_numeric: unsafe extern "C" fn(
        lo: u64,
        hi: i64,
        scale: c_int,
        out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
}

fn put_row<const N: usize>(
    rsi: *mut c_void,
    vals: [usize; N],
    nulls: [bool; N],
) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_cpg_srf_put(rsi, vals.as_ptr(), nulls.as_ptr(), eb) })
}

fn next_unit(src: *mut c_void, unit: &mut SiftColUnitC) -> Result<bool, SiftError> {
    let mut more = false;
    host_try(|eb| unsafe { sift_rs_col_next(src, unit, &mut more, eb) })?;
    Ok(more)
}

fn unit_stored_seg(unit: &SiftColUnitC) -> Option<(*mut SiftColSegmentC, u32)> {
    let mut seg_p: *mut c_void = ptr::null_mut();
    let mut u: u32 = 0;
    if unsafe { sift_col_unit_stored(unit, &mut seg_p, &mut u) } {
        Some((seg_p.cast::<SiftColSegmentC>(), u))
    } else {
        None
    }
}

/// Rust implementation of `sift_col_unit_aggs_sql` scan loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_col_unit_aggs_sql(
    rsi: *mut c_void,
    index: *mut c_void,
    src: *mut c_void,
    sc: *const SiftColSchema,
    leaf: c_int,
    cbs: *const PaggSqlCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cb = unsafe { &*cbs };
        let def = unsafe { &*(*sc).cols.add(leaf as usize) };
        let is_float = def.store == SIFT_COLS_F4 || def.store == SIFT_COLS_F8;
        let mut unit: SiftColUnitC = unsafe { MaybeUninit::zeroed().assume_init() };
        while next_unit(src, &mut unit)? {
            let Some((seg, u)) = unit_stored_seg(&unit) else {
                let mut v = [0usize; 11];
                let mut nl = [true; 11];
                nl[1] = false;
                nl[2] = false;
                nl[3] = false;
                v[1] = unit.sb as usize;
                v[2] = unit.nrows as usize;
                v[3] = 0;
                put_row(rsi, v, nl)?;
                continue;
            };
            let mut a: SiftCAggC = unsafe { MaybeUninit::zeroed().assume_init() };
            host_try(|eb| unsafe { sift_rs_cseg_agg(seg, leaf, u, &mut a, eb) })?;
            let mut exact = false;
            host_try(|eb| unsafe { sift_rs_pagg_unit_preagg_ok(&unit, &mut exact, eb) })?;
            let minmax = def.store != SIFT_COLS_STR && a.nnull < a.nvals;
            let mut v = [0usize; 11];
            let mut nl = [false; 11];
            v[0] = unsafe { (*seg).entry.seg_gen } as usize;
            v[1] = unit.sb as usize;
            v[2] = unit.nrows as usize;
            v[3] = usize::from(exact);
            v[4] = a.nvals as usize;
            v[5] = a.nnull as usize;
            nl[6] = !minmax;
            nl[7] = !minmax;
            if minmax {
                host_try(|eb| unsafe { (cb.key_text)(index, def, a.min, &mut v[6], eb) })?;
                host_try(|eb| unsafe { (cb.key_text)(index, def, a.max, &mut v[7], eb) })?;
            }
            nl[8] = !a.has_sums;
            nl[9] = !a.has_sums;
            if a.has_sums {
                let scale = if def.lane > 0 || def.lanes > 1 {
                    0
                } else {
                    c_int::from(def.scale)
                };
                host_try(|eb| unsafe {
                    (cb.w128_numeric)(a.sum.lo, a.sum.hi, scale, &mut v[8], eb)
                })?;
                host_try(|eb| unsafe {
                    (cb.w128_numeric)(a.sumsq.lo, a.sumsq.hi, 2 * scale, &mut v[9], eb)
                })?;
                nl[9] = (a.flags & SIFT_CAGG_SUMSQ_OVF) != 0;
            }
            nl[10] = !is_float;
            v[10] = unsafe { sift_cpg_f8_datum(a.sum_f) };
            put_row(rsi, v, nl)?;
        }
        Ok(())
    })
}

/// Rust implementation of `sift_col_unit_hists_sql` scan loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_col_unit_hists_sql(
    rsi: *mut c_void,
    index: *mut c_void,
    src: *mut c_void,
    mcxt: *mut HostMemCtx,
    sc: *const SiftColSchema,
    dim: c_int,
    meas: c_int,
    cbs: *const PaggSqlCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cb = unsafe { &*cbs };
        let dd = unsafe { &*(*sc).cols.add(dim as usize) };
        let md = if meas >= 0 {
            Some(unsafe { &*(*sc).cols.add(meas as usize) })
        } else {
            None
        };
        let mut unit: SiftColUnitC = unsafe { MaybeUninit::zeroed().assume_init() };
        while next_unit(src, &mut unit)? {
            let Some((seg, u)) = unit_stored_seg(&unit) else {
                continue;
            };
            let mut hd: SiftCHistDimC = unsafe { MaybeUninit::zeroed().assume_init() };
            let mut ok = false;
            host_try(|eb| unsafe {
                sift_rs_pagg_seg_hist(seg, u, dim, mcxt, &mut hd, &mut ok, eb)
            })?;
            if !ok {
                continue;
            }
            let slot = if meas >= 0 {
                unsafe { sift_cpagg_meas_slot(&hd, meas) }
            } else {
                -1
            };
            let mut exact = false;
            host_try(|eb| unsafe { sift_rs_pagg_unit_preagg_ok(&unit, &mut exact, eb) })?;
            let seg_gen = unsafe { (*seg).entry.seg_gen } as usize;
            let mut dict: *mut SiftCDictC = ptr::null_mut();
            if dd.store == SIFT_COLS_STR {
                host_try(|eb| unsafe { sift_rs_cseg_dict(seg, dim, &mut dict, eb) })?;
            }
            for g in 0..(hd.ngroups as usize) {
                let mut v = [0usize; 8];
                let mut nl = [false; 8];
                let is_null_group = hd.has_null && g + 1 == (hd.ngroups as usize);
                v[0] = seg_gen;
                v[1] = unit.sb as usize;
                v[2] = usize::from(exact);
                nl[3] = is_null_group;
                if !is_null_group {
                    let kg = unsafe { *hd.key.add(g) };
                    if dd.store == SIFT_COLS_STR {
                        let dr = unsafe { &*dict };
                        let cu = kg as u32 as usize;
                        let off0 = unsafe { *dr.off.add(cu) };
                        let off1 = unsafe { *dr.off.add(cu + 1) };
                        let sp = unsafe { dr.bytes.add(off0 as usize) };
                        host_try(|eb| unsafe {
                            sift_cpg_cstr_to_text(
                                sp.cast::<c_char>(),
                                (off1 - off0) as c_int,
                                &mut v[3],
                                eb,
                            )
                        })?;
                    } else {
                        host_try(|eb| unsafe { (cb.key_text)(index, dd, kg, &mut v[3], eb) })?;
                    }
                }
                v[4] = unsafe { *hd.count.add(g) } as usize;
                nl[5] = slot < 0;
                nl[6] = slot < 0;
                nl[7] = slot < 0;
                if slot >= 0 {
                    let su = slot as usize;
                    v[5] = unsafe { *hd.nn[su].add(g) } as usize;
                    nl[6] = hd.sum[su].is_null();
                    nl[7] = hd.sumf[su].is_null();
                    if !hd.sum[su].is_null() {
                        let sv = unsafe { *hd.sum[su].add(g) };
                        let scale = md.map_or(0, |m| c_int::from(m.scale));
                        host_try(|eb| unsafe {
                            (cb.w128_numeric)(sv.lo, sv.hi, scale, &mut v[6], eb)
                        })?;
                    }
                    if !hd.sumf[su].is_null() {
                        v[7] = unsafe { sift_cpg_f8_datum(*hd.sumf[su].add(g)) };
                    }
                }
                put_row(rsi, v, nl)?;
            }
        }
        Ok(())
    })
}

fn find_leaf_rs(
    index: *mut c_void,
    sc: *const SiftColSchema,
    desc: *mut c_void,
    name_p: *const c_char,
    scalar: bool,
) -> Result<c_int, SiftError> {
    let want = unsafe { core::ffi::CStr::from_ptr(name_p) }.to_bytes();
    let ncols = unsafe { (*sc).ncols.max(0) as usize };
    for c in 0..ncols {
        let def = unsafe { &*(*sc).cols.add(c) };
        if scalar && def.kind != SIFT_COLK_SCALAR {
            continue;
        }
        let candidate = if !def.path.is_null() && unsafe { *def.path } != 0 {
            def.path
        } else {
            unsafe { sift_cpg_pagg_attname(desc, def.attno) }
        };
        if !candidate.is_null()
            && unsafe { core::ffi::CStr::from_ptr(candidate) }.to_bytes() == want
        {
            return Ok(c as c_int);
        }
    }
    let iname = unsafe { core::ffi::CStr::from_ptr(sift_cpg_rel_name(index)) }.to_string_lossy();
    let nstr = String::from_utf8_lossy(want);
    let msg = format!("index \"{iname}\" has no leaf \"{nstr}\"\0");
    host_try(|eb| unsafe {
        sift_cpg_ereport_msg(PG_ERROR, msg.as_ptr().cast(), ptr::null(), ptr::null(), eb)
    })?;
    Ok(-1)
}

/// Full Rust driver for `sift.col_unit_agg` (`is_hist == false`) and `sift.col_unit_hist`
/// (`is_hist == true`), replacing `pagg_open`/`pagg_close`/`find_leaf` in `f1_pg_pagg.c`.
///
/// # Safety
/// `fcinfo`, `cbs`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_unit_pagg_sql(
    fcinfo: *mut c_void,
    is_hist: bool,
    cbs: *const PaggSqlCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut rsi = ptr::null_mut();
        host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
        let mut index = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_col_open_index(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE_I, &mut index, eb)
        })?;
        let mut heap = ptr::null_mut();
        let hoid = unsafe { sift_cpg_rel_indrelid(index) };
        let open_r =
            host_try(|eb| unsafe { sift_cpg_table_open(hoid, ACCESS_SHARE_I, &mut heap, eb) });
        if let Err(e) = open_r {
            unsafe { sift_cpg_index_close(index, ACCESS_SHARE_I) };
            return Err(e);
        }
        let work = (|| -> Result<(), SiftError> {
            let (mut major, mut sc, mut desc) = (0u16, ptr::null(), ptr::null_mut());
            host_try(|eb| unsafe {
                sift_cpg_pagg_index_info(index, &mut major, &mut sc, &mut desc, eb)
            })?;
            if major == 2 {
                return host_try(|eb| unsafe { sift_rs_col_check_access(heap, 0, eb) });
            }
            let mut snap = ptr::null_mut();
            host_try(|eb| unsafe { sift_cpg_active_snap(&mut snap, eb) })?;
            let mcxt = unsafe { sift_cpg_mcxt_current() };
            let mut src = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_rs_col_open(
                    heap,
                    index,
                    snap,
                    mcxt,
                    0,
                    ptr::null(),
                    ptr::null(),
                    &mut src,
                    eb,
                )
            })?;
            let run = (|| -> Result<(), SiftError> {
                host_try(|eb| unsafe {
                    sift_rs_col_begin_zones(src, ptr::null(), 0, ptr::null(), 0, 0, u32::MAX, eb)
                })?;
                let mut n1 = ptr::null_mut();
                host_try(|eb| unsafe { sift_cpg_arg_cstr(fcinfo, 1, &mut n1, eb) })?;
                if !is_hist {
                    let leaf = find_leaf_rs(index, sc, desc, n1, false)?;
                    host_try(|eb| unsafe {
                        sift_rs_col_unit_aggs_sql(rsi, index, src, sc, leaf, cbs, eb)
                    })
                } else {
                    let dim = find_leaf_rs(index, sc, desc, n1, true)?;
                    let meas = if !unsafe { sift_cpg_arg_isnull(fcinfo, 2) } {
                        let mut n2 = ptr::null_mut();
                        host_try(|eb| unsafe { sift_cpg_arg_cstr(fcinfo, 2, &mut n2, eb) })?;
                        find_leaf_rs(index, sc, desc, n2, true)?
                    } else {
                        -1
                    };
                    host_try(|eb| unsafe {
                        sift_rs_col_unit_hists_sql(rsi, index, src, mcxt, sc, dim, meas, cbs, eb)
                    })
                }
            })();
            let cr = host_try(|eb| unsafe { sift_rs_col_close(src, eb) });
            run.and(cr)
        })();
        unsafe {
            sift_cpg_table_close(heap, ACCESS_SHARE_I);
            sift_cpg_index_close(index, ACCESS_SHARE_I);
        }
        work
    })
}
