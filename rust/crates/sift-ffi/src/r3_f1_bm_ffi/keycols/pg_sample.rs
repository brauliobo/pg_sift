#![allow(unused_imports, dead_code)]
use super::pg_ops::*;

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_gorder_meta::{sift_cgord_leaf_ok, sift_cgord_leaf_time};
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_bm_ffi::keycols::KeycolsRelInfoC;
use crate::r3_f1_bm_ffi::keycols::cube::{ArrCandResC, CubeCandC, RowsPairC};
use crate::r3_f1_bm_ffi::keycols::gorder_point::GORD_AUTO_ROWS;
use crate::r3_f1_bm_ffi::leaf_b1::{b1_op, b1_q};

const R3_CUBE_STRETCHES: usize = 8;
const R3_CUBE_STRETCH_BLOCKS: u32 = 256;
const R3_CUBE_SET_SLOTS: usize = 1024;
const R3_ROWS_CAP: usize = 1 << 16;
const R3_ROWS_CELLS_LIM: u32 = 4096;
const R3_ROWS_SLOTS: usize = 4 * (R3_ROWS_CELLS_LIM as usize);
const R3_ARR_SET_BITS: u32 = 19;
const R3_ARR_SAMPLE_ROWS: usize = 4096;
const R3_ARR_SAMPLE_ELEMS: u64 = 200_000;
use sift_abi::pg::{
    DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, TIMESTAMPOID,
    TIMESTAMPTZOID,
};

pub(crate) unsafe fn sift_r3_kc_cube_sample(
    heap: *mut c_void,
    cands: *mut CubeCandC,
    n: c_int,
    nst_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut nblocks = 0u32;
    // SAFETY: fetch heap nblocks.
    let st = unsafe { sift_r3_kc_heap_nblocks(heap, &mut nblocks, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let nst = R3_CUBE_STRETCHES.min(nblocks.div_ceil(R3_CUBE_STRETCH_BLOCKS) as usize);
    // SAFETY: valid out pointer.
    unsafe { *nst_out = nst as c_int };
    if nst == 0 || n <= 0 {
        return SiftStatus::Ok;
    }
    let mut lc = CpgCall::default();
    // SAFETY: fetch `cube_groups` limit.
    let st = unsafe { b1_op(25, &mut lc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let lim = lc.u[0] as u32;
    let nu = n as usize;
    let mut sets = vec![0u64; nu * R3_CUBE_SET_SLOTS];
    let mut seen = vec![0u32; nu];
    let cur = unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_current() };
    let mut row_cx = ptr::null_mut();
    // SAFETY: creates small per-row context.
    let st = unsafe {
        crate::r3_f1_bm_ffi::leaf_b1::sift_r3_mcxt_create(
            cur,
            c"sift cube ranking row".as_ptr(),
            true,
            &mut row_cx,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut out_st = SiftStatus::Ok;
    for s in 0..nst {
        let start = ((s as u64) * u64::from(nblocks) / (nst as u64)) as u32;
        let len = R3_CUBE_STRETCH_BLOCKS.min(nblocks / (nst as u32));
        let mut sc = CpgCall::default();
        sc.i[0] = 0;
        sc.p[0] = heap;
        sc.u[0] = u64::from(start);
        sc.u[1] = u64::from(len);
        sc.b[0] = true;
        // SAFETY: opens bounded heap scan + slot.
        let st = unsafe { b1_op(19, &mut sc, err) };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        let scan = sc.u[0] as usize as *mut c_void;
        let slot = sc.p[1];
        sets.fill(0);
        seen.fill(0);
        loop {
            let mut nc = CpgCall::default();
            nc.i[0] = 1;
            nc.p[0] = scan;
            nc.p[1] = slot;
            // SAFETY: reads next tuple.
            let st = unsafe { b1_op(19, &mut nc, err) };
            if st != SiftStatus::Ok {
                out_st = st;
                break;
            }
            if nc.u[0] == 0 {
                break;
            }
            // SAFETY: switches to `row_cx`, hashes candidate columns, restores & resets.
            let old = unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_switch(row_cx) };
            for i in 0..nu {
                if seen[i] > lim {
                    continue;
                }
                let mut kc = CpgCall::default();
                kc.p[0] = heap;
                kc.p[1] = slot;
                // SAFETY: `cands[i]` is valid.
                kc.i[0] = i64::from(unsafe { (*cands.add(i)).hatt });
                let st = unsafe { b1_op(23, &mut kc, err) };
                if st != SiftStatus::Ok {
                    out_st = st;
                    break;
                }
                unsafe {
                    crate::r3_f1_bm_ffi::root::scan_sample_ffi::sift_rs_kc_cube_set_insert(
                        sets.as_mut_ptr().add(i * R3_CUBE_SET_SLOTS),
                        R3_CUBE_SET_SLOTS as u32,
                        &mut seen[i],
                        kc.u[0],
                    );
                }
            }
            // SAFETY: restores caller context and resets `row_cx`.
            unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_switch(old) };
            let st_r = unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_reset(row_cx, err) };
            if out_st != SiftStatus::Ok {
                break;
            }
            if st_r != SiftStatus::Ok {
                out_st = st_r;
                break;
            }
        }
        let mut cc = CpgCall::default();
        cc.i[0] = 2;
        cc.p[0] = scan;
        cc.p[1] = slot;
        let mut eb2 = SiftErrBuf::zeroed();
        // SAFETY: closes scan and drops slot.
        let _ = unsafe { b1_op(19, &mut cc, &mut eb2) };
        if out_st != SiftStatus::Ok {
            break;
        }
        for i in 0..nu {
            // SAFETY: updates candidate aggregates.
            unsafe {
                (*cands.add(i)).fit += u32::from(seen[i] <= lim);
                (*cands.add(i)).groups += u64::from(seen[i]);
            }
        }
    }
    let mut eb2 = SiftErrBuf::zeroed();
    // SAFETY: deletes temporary row context.
    let _ = unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_delete(row_cx, &mut eb2) };
    out_st
}

pub(crate) unsafe fn sift_r3_kc_rows_sample(
    heap: *mut c_void,
    cands: *const CubeCandC,
    m: c_int,
    nst: c_int,
    pr_out: *mut RowsPairC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut nblocks = 0u32;
    // SAFETY: fetch heap nblocks.
    let st = unsafe { sift_r3_kc_heap_nblocks(heap, &mut nblocks, err) };
    if st != SiftStatus::Ok || m <= 0 || nst <= 0 {
        return st;
    }
    let mu = m as usize;
    let mut keys = vec![vec![0u64; R3_ROWS_CAP]; mu];
    let mut tab = vec![0u64; R3_ROWS_SLOTS];
    let cur = unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_current() };
    let mut row_cx = ptr::null_mut();
    // SAFETY: creates small per-row context.
    let st = unsafe {
        crate::r3_f1_bm_ffi::leaf_b1::sift_r3_mcxt_create(
            cur,
            c"sift rows rollup row".as_ptr(),
            true,
            &mut row_cx,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut out_st = SiftStatus::Ok;
    for s in 0..(nst as usize) {
        let start = ((s as u64) * u64::from(nblocks) / (nst as u64)) as u32;
        let len = R3_CUBE_STRETCH_BLOCKS.min(nblocks / (nst as u32));
        let mut sc = CpgCall::default();
        sc.i[0] = 0;
        sc.p[0] = heap;
        sc.u[0] = u64::from(start);
        sc.u[1] = u64::from(len);
        sc.b[0] = true;
        // SAFETY: opens scan + slot.
        let st = unsafe { b1_op(19, &mut sc, err) };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        let scan = sc.u[0] as usize as *mut c_void;
        let slot = sc.p[1];
        let mut rows = 0usize;
        while rows < R3_ROWS_CAP {
            let mut nc = CpgCall::default();
            nc.i[0] = 1;
            nc.p[0] = scan;
            nc.p[1] = slot;
            // SAFETY: reads next tuple.
            let st = unsafe { b1_op(19, &mut nc, err) };
            if st != SiftStatus::Ok {
                out_st = st;
                break;
            }
            if nc.u[0] == 0 {
                break;
            }
            let old = unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_switch(row_cx) };
            for k in 0..mu {
                let mut kc = CpgCall::default();
                kc.p[0] = heap;
                kc.p[1] = slot;
                // SAFETY: `cands[k]` valid.
                kc.i[0] = i64::from(unsafe { (*cands.add(k)).hatt });
                let st = unsafe { b1_op(23, &mut kc, err) };
                if st != SiftStatus::Ok {
                    out_st = st;
                    break;
                }
                keys[k][rows] = kc.u[0];
            }
            unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_switch(old) };
            let st_r = unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_reset(row_cx, err) };
            if out_st != SiftStatus::Ok {
                break;
            }
            if st_r != SiftStatus::Ok {
                out_st = st_r;
                break;
            }
            rows += 1;
        }
        let mut cc = CpgCall::default();
        cc.i[0] = 2;
        cc.p[0] = scan;
        cc.p[1] = slot;
        let mut eb2 = SiftErrBuf::zeroed();
        // SAFETY: closes scan and drops slot.
        let _ = unsafe { b1_op(19, &mut cc, &mut eb2) };
        if out_st != SiftStatus::Ok {
            break;
        }
        let limit = (rows as u32 / 10).min(R3_ROWS_CELLS_LIM);
        for x in 0..mu {
            for y in (x + 1)..mu {
                let mut cells = 0u32;
                // SAFETY: counts pair cells in Rust.
                if unsafe {
                    crate::r3_f1_bm_ffi::root::scan_sample_ffi::sift_rs_kc_rows_pair_count(
                        keys[x].as_ptr(),
                        keys[y].as_ptr(),
                        rows as u32,
                        limit,
                        tab.as_mut_ptr(),
                        R3_ROWS_SLOTS as u32,
                        &mut cells,
                    )
                } {
                    // SAFETY: `pr_out` has `m * m` entries.
                    unsafe {
                        (*pr_out.add(x * mu + y)).ok += 1;
                        (*pr_out.add(x * mu + y)).cells += u64::from(cells);
                    }
                }
            }
        }
    }
    let mut eb2 = SiftErrBuf::zeroed();
    let _ = unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_delete(row_cx, &mut eb2) };
    out_st
}

struct ArrSetCtx {
    slot: *mut u64,
    n: *mut u64,
}

unsafe extern "C" fn arr_el_add_cb(arg: *mut c_void, h: u64) {
    // SAFETY: `arg` points to stack `ArrSetCtx` in `sample_arr_row`.
    unsafe {
        let ctx = &*arg.cast::<ArrSetCtx>();
        let _ = crate::r3_f1_bm_ffi::root::scan_sample_ffi::sift_rs_kc_arr_set_add(
            ctx.slot,
            1u64 << R3_ARR_SET_BITS,
            ctx.n,
            h,
        );
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn sample_arr_row(
    slot: *mut c_void,
    cands: *mut ArrCandResC,
    arrs: &mut [Vec<u64>],
    els: &mut [Vec<u64>],
    byvals: &[bool],
    row_cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: switches into `row_cx` for detoasting and restores before returning.
    let old = unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_switch(row_cx) };
    let mut out_st = SiftStatus::Ok;
    for k in 0..arrs.len() {
        // SAFETY: `cands[k]` valid.
        let cr = unsafe { &mut *cands.add(k) };
        cr.seen += 1;
        let mut el_ctx = ArrSetCtx {
            slot: els[k].as_mut_ptr(),
            n: &raw mut cr.distinct_els,
        };
        let mut c = CpgCall::default();
        c.p[0] = slot;
        c.p[1] = arr_el_add_cb as *mut c_void;
        c.p[2] = (&raw mut el_ctx).cast();
        c.p[3] = (&raw const cr.distinct_els).cast_mut().cast();
        c.i[0] = i64::from(cr.hatt);
        c.b[0] = byvals[k];
        c.u[2] = R3_ARR_SAMPLE_ELEMS;
        // SAFETY: guarded in `sift_f1b1_op`.
        let st = unsafe { b1_op(24, &mut c, err) };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        if c.b[1] {
            cr.rows += 1;
            cr.bytes += c.u[0];
            cr.elems += c.u[2];
            // SAFETY: updates distinct array hash set.
            unsafe {
                let _ = crate::r3_f1_bm_ffi::root::scan_sample_ffi::sift_rs_kc_arr_set_add(
                    arrs[k].as_mut_ptr(),
                    1u64 << R3_ARR_SET_BITS,
                    &mut cr.distinct_arrs,
                    c.u[1],
                );
            }
        }
    }
    unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_switch(old) };
    let st_r = unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_reset(row_cx, err) };
    if out_st != SiftStatus::Ok {
        out_st
    } else {
        st_r
    }
}

pub(crate) unsafe fn sift_r3_kc_arr_sample(
    heap: *mut c_void,
    index: *mut c_void,
    sample: *const c_void,
    cands_out: *mut ArrCandResC,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut q0 = CpgCall::default();
    q0.p[0] = index;
    q0.i[0] = 0;
    // SAFETY: non-throwing relcache read of `indnkeyatts` (without opening `sift_col_rel`).
    unsafe { b1_q(5, &mut q0) };
    let indnkeyatts = q0.i[3] as c_int;
    let mut nblocks = 0u32;
    let st = unsafe { sift_r3_kc_heap_nblocks(heap, &mut nblocks, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let nst = R3_CUBE_STRETCHES.min(nblocks.div_ceil(R3_CUBE_STRETCH_BLOCKS) as usize);
    let mut arrs = Vec::<Vec<u64>>::new();
    let mut els = Vec::<Vec<u64>>::new();
    let mut byvals = Vec::<bool>::new();
    for i in 0..indnkeyatts {
        if arrs.len() >= 16 {
            break;
        }
        let mut q = CpgCall::default();
        q.p[0] = index;
        q.i[0] = i64::from(i);
        // SAFETY: non-throwing relcache read.
        let ty = unsafe { b1_q(5, &mut q) } as u32;
        let hatt = q.i[0] as i16;
        if hatt == 0 {
            continue;
        }
        let mut ac = CpgCall::default();
        ac.u[0] = u64::from(ty);
        ac.p[0] = q.p[0];
        // SAFETY: checks array element type & identifier quoting.
        let st = unsafe { b1_op(18, &mut ac, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let elem = ac.u[0] as u32;
        if !ac.b[2] {
            continue;
        }
        let k = arrs.len();
        // SAFETY: `cands_out` has space for up to 16 entries.
        unsafe {
            *cands_out.add(k) = ArrCandResC {
                idx: i,
                hatt,
                is_int: elem == INT2OID || elem == INT4OID || elem == INT8OID,
                elem_type: match elem {
                    INT2OID => c"int2".as_ptr(),
                    INT4OID => c"int4".as_ptr(),
                    INT8OID => c"int8".as_ptr(),
                    _ => c"text".as_ptr(),
                },
                seen: 0,
                rows: 0,
                elems: 0,
                bytes: 0,
                distinct_arrs: 0,
                distinct_els: 0,
            };
        }
        byvals.push(ac.b[3]);
        arrs.push(vec![0u64; 1usize << R3_ARR_SET_BITS]);
        els.push(vec![0u64; 1usize << R3_ARR_SET_BITS]);
    }
    // SAFETY: valid out pointer.
    unsafe { *n_out = arrs.len() as c_int };
    if arrs.is_empty() {
        return SiftStatus::Ok;
    }
    let cur = unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_current() };
    let mut row_cx = ptr::null_mut();
    // SAFETY: creates temporary per-row context.
    let st = unsafe {
        crate::r3_f1_bm_ffi::leaf_b1::sift_r3_mcxt_create(
            cur,
            c"sift array sample row".as_ptr(),
            false,
            &mut row_cx,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut out_st = SiftStatus::Ok;
    if !sample.is_null() {
        let mut sc = CpgCall::default();
        sc.i[0] = 6;
        sc.p[0] = sample.cast_mut();
        let st = unsafe { b1_op(19, &mut sc, err) };
        if st != SiftStatus::Ok {
            out_st = st;
        } else {
            let sample_nrows = sc.u[0] as usize;
            let mut slc = CpgCall::default();
            slc.i[0] = 3;
            slc.p[0] = heap;
            let st = unsafe { b1_op(19, &mut slc, err) };
            if st != SiftStatus::Ok {
                out_st = st;
            } else {
                let slot = slc.u[0] as usize as *mut c_void;
                let rows = sample_nrows.min(R3_ARR_SAMPLE_ROWS);
                for r in 0..rows {
                    let idx = (r as u64 * sample_nrows as u64 / rows as u64) as u64;
                    let mut stc = CpgCall::default();
                    stc.i[0] = 4;
                    stc.p[0] = sample.cast_mut();
                    stc.p[1] = slot;
                    stc.u[0] = idx;
                    let st = unsafe { b1_op(19, &mut stc, err) };
                    if st != SiftStatus::Ok {
                        out_st = st;
                        break;
                    }
                    let st = unsafe {
                        sample_arr_row(slot, cands_out, &mut arrs, &mut els, &byvals, row_cx, err)
                    };
                    if st != SiftStatus::Ok {
                        out_st = st;
                        break;
                    }
                }
                let mut dc = CpgCall::default();
                dc.i[0] = 5;
                dc.p[0] = slot;
                let mut eb2 = SiftErrBuf::zeroed();
                let _ = unsafe { b1_op(19, &mut dc, &mut eb2) };
            }
        }
    } else {
        for s in 0..nst {
            let start = ((s as u64) * u64::from(nblocks) / (nst as u64)) as u32;
            let len = R3_CUBE_STRETCH_BLOCKS.min(nblocks / (nst as u32));
            let mut sc = CpgCall::default();
            sc.i[0] = 0;
            sc.p[0] = heap;
            sc.u[0] = u64::from(start);
            sc.u[1] = u64::from(len);
            sc.b[0] = true;
            let st = unsafe { b1_op(19, &mut sc, err) };
            if st != SiftStatus::Ok {
                out_st = st;
                break;
            }
            let scan = sc.u[0] as usize as *mut c_void;
            let slot = sc.p[1];
            for _ in 0..(R3_ARR_SAMPLE_ROWS / nst) {
                let mut nc = CpgCall::default();
                nc.i[0] = 1;
                nc.p[0] = scan;
                nc.p[1] = slot;
                let st = unsafe { b1_op(19, &mut nc, err) };
                if st != SiftStatus::Ok {
                    out_st = st;
                    break;
                }
                if nc.u[0] == 0 {
                    break;
                }
                let st = unsafe {
                    sample_arr_row(slot, cands_out, &mut arrs, &mut els, &byvals, row_cx, err)
                };
                if st != SiftStatus::Ok {
                    out_st = st;
                    break;
                }
            }
            let mut cc = CpgCall::default();
            cc.i[0] = 2;
            cc.p[0] = scan;
            cc.p[1] = slot;
            let mut eb2 = SiftErrBuf::zeroed();
            let _ = unsafe { b1_op(19, &mut cc, &mut eb2) };
            if out_st != SiftStatus::Ok {
                break;
            }
        }
    }
    let mut eb2 = SiftErrBuf::zeroed();
    let _ = unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_delete(row_cx, &mut eb2) };
    out_st
}

// =========================================================================
// Direct C-ABI exports (replacing C trampolines in `f1_pg_keycols.c`)
// =========================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn keycols_col_stats(
    heap: *mut c_void,
    hatt: i16,
    ndistinct: *mut f64,
    corr: *mut f64,
    width: *mut i32,
) -> bool {
    let mut ok = false;
    // SAFETY: zero live Rust `Drop` values on stack across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_kc_col_stats(heap, hatt, ndistinct, corr, width, &mut ok, eb)
        })
    };
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_scope_key(
    heap: *mut c_void,
    index: *mut c_void,
    build: bool,
) -> *const c_char {
    let mut out = ptr::null();
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::keycols::sift_rs_col_scope_key(heap, index, build, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_auto_keys(heap: *mut c_void, index: *mut c_void) -> bool {
    let mut out = false;
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::keycols::sift_rs_col_auto_keys(heap, index, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_auto_keys_report(index: *mut c_void) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::keycols::report::sift_rs_col_auto_keys_report(index, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_auto_paths(
    heap: *mut c_void,
    index: *mut c_void,
    sample: *const c_void,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::keycols::cube::sift_rs_col_auto_paths(heap, index, sample, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_auto_cube(heap: *mut c_void, index: *mut c_void) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::keycols::cube::sift_rs_col_auto_cube(heap, index, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_auto_arrlen(index: *mut c_void) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::keycols::cube::sift_rs_col_auto_arrlen(index, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_auto_rows(heap: *mut c_void, index: *mut c_void) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::keycols::cube::sift_rs_col_auto_rows(heap, index, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_group_reason(
    heap: *mut c_void,
    index: *mut c_void,
    name: *const c_char,
) -> *const c_char {
    let mut out = ptr::null();
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::keycols::gorder_point::sift_rs_col_group_reason(
                heap, index, name, &mut out, eb,
            )
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_auto_gorder(heap: *mut c_void, index: *mut c_void, layout: bool) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::keycols::gorder_point::sift_rs_col_auto_gorder(
                heap, index, layout, eb,
            )
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_auto_point(heap: *mut c_void, index: *mut c_void) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::keycols::gorder_point::sift_rs_col_auto_point(heap, index, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_build_gap(heap: *mut c_void, index: *mut c_void) -> u32 {
    let mut out = 0u32;
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::keycols::point_auto::sift_rs_col_build_gap(
                heap, index, &mut out, eb,
            )
        })
    };
    out
}
