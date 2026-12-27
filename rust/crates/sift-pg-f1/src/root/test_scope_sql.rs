//! `SIFT_TESTING` scope SQL helpers (replaces orchestration & SRF loops in `col_f1_test_d.c`).

use crate::common::host_out;
use crate::seg::seg_core::cseg_close_impl;
use crate::seg::seg_core::cseg_open_impl;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::col::SIFT_COLD_SCOPE;
use sift_abi::ffi::CItemPointerData;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_scope_plan::legs::{
    ScopeCounts, scope_changed_price, scope_entity_price, scope_refresh_price, scope_units_price,
};

use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_arg_bool, sift_cpg_arg_f64, sift_cpg_arg_i32, sift_cpg_arg_i64, sift_cpg_cstr_to_text,
    sift_cpg_f8_datum, sift_cpg_get_attname, sift_cpg_tid_datum, sift_cpg_tuple_form_datum,
};
use crate::conn::sift_conn_why_name;
use crate::core::SiftColBatchC;
use crate::seg::maint_exports::sift_rs_cseg_decode_unit;

use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::consts::{MAINT_HALF, SIFT_CONN_OK};

pub use crate::col::scope::decl::SiftScopeLegC;

pub use crate::col::scope::journal::SiftConnStampC;

fn cstr_ptr_datum(s: *const c_char) -> Result<usize, SiftError> {
    let bytes = unsafe { CStr::from_ptr(s) }.to_bytes();
    host_out(0usize, |output, err| unsafe {
        sift_cpg_cstr_to_text(
            bytes.as_ptr().cast::<c_char>(),
            bytes.len() as c_int,
            output,
            err,
        )
    })
}

use crate::common::put_row;

/// Emits `(ordinal, key)` rows for `sift_test_scope_expand`.
///
/// # Safety
/// `rows` and `keys` must have `entries` elements.
pub unsafe fn sift_rs_test_scope_expand_emit(
    rsi: *mut c_void,
    rows: *const u32,
    keys: *const i64,
    entries: u32,
) -> Result<(), SiftError> {
    for (i, &r) in unsafe { sift_pg_base::guard::opt_slice(rows, entries as usize) }
        .iter()
        .enumerate()
    {
        let k = unsafe { *keys.add(i) };
        put_row(rsi, [r as usize, k as usize], [false, false])?;
    }
    Ok(())
}

/// Runs `sift_test_col_scope_entries` loop over immutable scope segments.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_scope_entries(
    rsi: *mut c_void,
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    batch: *mut SiftColBatchC,
    visible_only: bool,
    vis_fetch_cb: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            tid: *mut CItemPointerData,
            ok: *mut bool,
            err: *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    vis_ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                for e in sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) {
                    if e.kind != SIFT_SEG_IMMUTABLE || (e.flags & SIFT_SEG_SCOPE) == 0 {
                        continue;
                    }
                    let seg = cseg_open_impl(index, e, mcxt)?;
                    let res = (|| -> Result<(), SiftError> {
                        let sg = &*seg;
                        let sc = &*sg.schema;
                        for u in 0..sg.nsb {
                            sift_rs_cseg_decode_unit(
                                seg,
                                u,
                                batch,
                                ptr::null(),
                                ptr::null(),
                                ptr::null_mut(),
                            )?;
                            let b = &*batch;
                            for (r, &k) in sift_pg_base::guard::opt_slice(b.keys, b.nrows as usize)
                                .iter()
                                .enumerate()
                            {
                                let mut tid = CItemPointerData {
                                    bi_hi: ((k >> 32) & 0xFFFF) as u16,
                                    bi_lo: ((k >> 16) & 0xFFFF) as u16,
                                    ip_posid: (k & 0xFFFF) as u16,
                                };
                                if visible_only {
                                    let mut vis_ok = false;
                                    if let Some(f) = vis_fetch_cb {
                                        host_result!(f(vis_ctx, &mut tid, &mut vis_ok))?;
                                    }
                                    if !vis_ok {
                                        continue;
                                    }
                                }
                                let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
                                let mut ord: i32 = 0;
                                for c in 0..(sc.ncols.max(0) as usize) {
                                    let def = &*sc.cols.add(c);
                                    if (def.flags & SIFT_COLD_SCOPE) == 0 {
                                        continue;
                                    }
                                    let col = &*b.col.add(c);
                                    let is_null = !col.nulls.is_null()
                                        && (((*col.nulls.add(r >> 6)) >> (r & 63)) & 1) != 0;
                                    if !is_null {
                                        let td = host_out(0usize, |output, err| {
                                            sift_cpg_tid_datum(blk, tid.ip_posid, output, err)
                                        })?;
                                        let kv = *col.key.add(r);
                                        put_row(
                                            rsi,
                                            [
                                                e.seg_gen as usize,
                                                u as usize,
                                                td,
                                                ord as u32 as usize,
                                                kv as usize,
                                            ],
                                            [false; 5],
                                        )?;
                                    }
                                    ord += 1;
                                }
                            }
                        }
                        Ok(())
                    })();
                    let _ = cseg_close_impl(seg);
                    res?;
                }
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// Emits `(scope, journal, lineage, xmin)` rows for `sift_test_col_scope_floor`.
///
/// # Safety
/// `floors` must have `nscopes * 3` entries; `njournals` must have `nscopes` entries.
pub unsafe extern "C" fn sift_rs_test_scope_floor_emit(
    rsi: *mut c_void,
    nscopes: c_int,
    njournals: *const c_int,
    floors: *const SiftConnStampC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            for s in 0..(nscopes.max(0) as usize) {
                let nj = unsafe { *njournals.add(s) }.max(0) as usize;
                for j in 0..nj {
                    let st = unsafe { &*floors.add(s * 3 + j) };
                    put_row(
                        rsi,
                        [s, j, st.lineage as usize, st.xmin as usize],
                        [false; 4],
                    )?;
                }
            }
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Emits rows for `sift_test_scope_stamps`.
///
/// # Safety
/// `st` must have at least `nj` entries when `why == 0`.
pub unsafe fn sift_rs_test_scope_stamps_emit(
    rsi: *mut c_void,
    why: c_int,
    nj: c_int,
    st: *const SiftConnStampC,
) -> Result<(), SiftError> {
    let why_d = cstr_ptr_datum(sift_conn_why_name(why))?;
    let count = if why == SIFT_CONN_OK {
        nj.max(0) as usize
    } else {
        1
    };
    let bad = why != SIFT_CONN_OK;
    for (j, s) in unsafe { sift_pg_base::guard::opt_slice(st, count) }
        .iter()
        .enumerate()
    {
        put_row(
            rsi,
            [j, s.lineage as usize, s.xmin as usize, why_d],
            [bad, bad, bad, false],
        )?;
    }
    Ok(())
}

/// Emits `(why, key)` rows for `sift_test_scope_journal_changes` and `sift_test_conn_changed`.
///
/// # Safety
/// `keys` must have `nkeys` elements when non-null.
pub unsafe fn sift_rs_test_changed_emit(
    rsi: *mut c_void,
    why: c_int,
    keys: *const i64,
    nkeys: u32,
) -> Result<(), SiftError> {
    let why_d = cstr_ptr_datum(sift_conn_why_name(why))?;
    if why != SIFT_CONN_OK || nkeys == 0 {
        put_row(rsi, [why_d, 0], [false, true])?;
    } else {
        for &k in unsafe { sift_pg_base::guard::opt_slice(keys, nkeys as usize) } {
            put_row(rsi, [why_d, k as usize], [false, false])?;
        }
    }
    Ok(())
}

/// Computes and forms tuple datum for `sift_test_scope_price` or `sift_test_scope_refresh`.
///
/// # Safety
/// `fcinfo` and `out` must be valid.
pub unsafe fn sift_rs_test_scope_price_sql(
    fcinfo: *mut sift_abi::HostCallInfo,
    is_refresh: bool,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            if !is_refresh {
                let c = ScopeCounts {
                    nkeys: unsafe { sift_cpg_arg_i32(fcinfo, 0) } as u32,
                    once: unsafe { sift_cpg_arg_bool(fcinfo, 1) },
                    units: unsafe { sift_cpg_arg_i64(fcinfo, 2) } as u64,
                    entries: unsafe { sift_cpg_arg_i64(fcinfo, 3) } as u64,
                    preagg: unsafe { sift_cpg_arg_f64(fcinfo, 4) },
                    entry_instr: unsafe { sift_cpg_arg_f64(fcinfo, 5) },
                    drops: unsafe { sift_cpg_arg_i32(fcinfo, 6) } as u32,
                    key_pairs: unsafe { sift_cpg_arg_i64(fcinfo, 7) } as u64,
                    changed: unsafe { sift_cpg_arg_i64(fcinfo, 8) } as u64,
                    patch_units: unsafe { sift_cpg_arg_i64(fcinfo, 9) } as u64,
                    patch_scan_rows: unsafe { sift_cpg_arg_i64(fcinfo, 10) } as u64,
                    delta_rows: unsafe { sift_cpg_arg_i64(fcinfo, 11) } as u64,
                    pairs: unsafe { sift_cpg_arg_i64(fcinfo, 12) } as u64,
                    path_rows: unsafe { sift_cpg_arg_i64(fcinfo, 13) } as u64,
                    path_units: unsafe { sift_cpg_arg_i64(fcinfo, 14) } as u64,
                    scan_pairs: unsafe { sift_cpg_arg_i64(fcinfo, 15) } as u64,
                    topn: unsafe { sift_cpg_arg_bool(fcinfo, 16) },
                    walk_units: unsafe { sift_cpg_arg_i64(fcinfo, 17) } as u64,
                    group_frac: unsafe { sift_cpg_arg_f64(fcinfo, 18) },
                    group_units: unsafe { sift_cpg_arg_f64(fcinfo, 19) },
                    skip: unsafe { sift_cpg_arg_f64(fcinfo, 20) },
                };
                let vals = [
                    unsafe { sift_cpg_f8_datum(scope_units_price(&c)) },
                    unsafe { sift_cpg_f8_datum(scope_entity_price(&c)) },
                ];
                let nulls = [false, false];
                unsafe {
                    sift_pg_base::host_result!(sift_cpg_tuple_form_datum(
                        fcinfo,
                        vals.as_ptr(),
                        nulls.as_ptr(),
                        out
                    ))
                }?;
            } else {
                let c = ScopeCounts {
                    changed: unsafe { sift_cpg_arg_i64(fcinfo, 3) } as u64,
                    patch_units: unsafe { sift_cpg_arg_i64(fcinfo, 4) } as u64,
                    patch_scan_rows: unsafe { sift_cpg_arg_i64(fcinfo, 5) } as u64,
                    delta_rows: unsafe { sift_cpg_arg_i64(fcinfo, 6) } as u64,
                    ..Default::default()
                };
                let rows = unsafe { sift_cpg_arg_i64(fcinfo, 0) } as u64;
                let entries = unsafe { sift_cpg_arg_i64(fcinfo, 1) } as u64;
                let cols = unsafe { sift_cpg_arg_i32(fcinfo, 2) };
                let refresh =
                    scope_refresh_price(rows, entries, (entries as f64) * f64::from(cols));
                let read = scope_changed_price(&c);
                let reads = (MAINT_HALF * refresh / read.max(1.0)).ceil() as i64;
                let vals = [
                    unsafe { sift_cpg_f8_datum(refresh) },
                    unsafe { sift_cpg_f8_datum(read) },
                    reads as usize,
                ];
                let nulls = [false, false, read == 0.0];
                unsafe {
                    sift_pg_base::host_result!(sift_cpg_tuple_form_datum(
                        fcinfo,
                        vals.as_ptr(),
                        nulls.as_ptr(),
                        out
                    ))
                }?;
            }
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Emits `(leg, rel, member, key, btree, pred, via_rel, via_join, via_member, via_btree, via_pred)` rows.
///
/// # Safety
/// `legs` must have `n` entries.
pub unsafe extern "C" fn sift_rs_test_scope_legs_emit(
    rsi: *mut c_void,
    legs: *const SiftScopeLegC,
    n: c_int,
    pred_text_cb: unsafe extern "C" fn(
        rel: u32,
        pred: *mut c_void,
        isnull: *mut bool,
        out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let att_datum = |rel: u32, att: i16| -> Result<usize, SiftError> {
                let s: *mut c_char = host_out(ptr::null_mut(), |output, err| unsafe {
                    sift_cpg_get_attname(rel, att, output, err)
                })?;
                cstr_ptr_datum(s)
            };
            for (i, l) in unsafe { sift_pg_base::guard::opt_slice(legs, n.max(0) as usize) }
                .iter()
                .enumerate()
            {
                let joined = l.via_rel != 0;
                let mut vals = [0usize; 11];
                let mut nulls = [false; 11];
                vals[0] = i;
                vals[1] = l.rel as usize;
                vals[2] = att_datum(l.rel, l.member)?;
                vals[3] = att_datum(l.rel, l.key)?;
                vals[4] = l.btree as usize;
                unsafe { host_result!(pred_text_cb(l.rel, l.pred, &mut nulls[5], &mut vals[5])) }?;
                if joined {
                    vals[6] = l.via_rel as usize;
                    vals[7] = att_datum(l.via_rel, l.via_join)?;
                    vals[8] = att_datum(l.via_rel, l.via_member)?;
                    vals[9] = l.via_btree as usize;
                    unsafe {
                        sift_pg_base::host_result!(pred_text_cb(
                            l.via_rel,
                            l.via_pred,
                            &mut nulls[10],
                            &mut vals[10]
                        ))
                    }?;
                } else {
                    for k in 6..11 {
                        nulls[k] = true;
                    }
                }
                put_row(rsi, vals, nulls)?;
            }
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Binary-searches sorted `members[0..n]` for `fk` (replaces `bsearch` in `col_f1_test_d.c`).
///
/// # Safety
/// `members` must have `n` sorted elements when `n > 0`.
pub unsafe extern "C" fn sift_rs_test_i64_contains(members: *const i64, n: u32, fk: i64) -> bool {
    if members.is_null() || n == 0 {
        return false;
    }
    let slice = unsafe { core::slice::from_raw_parts(members, n as usize) };
    slice.binary_search(&fk).is_ok()
}

/// Forms a `(lineage, xmin, why)` or `(paid, half)` or `(lineage, records, trim)` composite datum.
///
/// # Safety
/// `fcinfo` and `out` must be valid.
pub unsafe fn sift_rs_test_take_or_gen_tuple(
    fcinfo: *mut sift_abi::HostCallInfo,
    mode: c_int,
    a_i64: i64,
    b_u64: u64,
    c_u32: u32,
    b_f64: f64,
    flag: bool,
    why: c_int,
    out: *mut usize,
) -> Result<(), SiftError> {
    let mut vals = [0usize; 3];
    let mut nulls = [false; 3];
    let _ = MaybeUninit::<u8>::uninit();
    match mode {
        0 => {
            // scope_take / conn_take: (lineage, xmin, why_name)
            vals[0] = a_i64 as usize;
            vals[1] = c_u32 as usize;
            vals[2] = cstr_ptr_datum(sift_conn_why_name(why))?;
            nulls[0] = why != SIFT_CONN_OK;
            nulls[1] = why != SIFT_CONN_OK;
        }
        1 => {
            // scope_balance: (paid, half)
            vals[0] = a_i64 as usize;
            vals[1] = unsafe { sift_cpg_f8_datum(b_f64) };
        }
        2 => {
            // conn_gen: (lineage, records, trim)
            vals[0] = a_i64 as usize;
            vals[1] = b_u64 as usize;
            vals[2] = c_u32 as usize;
            nulls[2] = !flag || c_u32 == 0;
        }
        _ => {}
    }
    unsafe {
        sift_pg_base::host_result!(sift_cpg_tuple_form_datum(
            fcinfo,
            vals.as_ptr(),
            nulls.as_ptr(),
            out
        ))
    }
}
