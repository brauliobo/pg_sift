use super::pg_ops::*;
use crate::leaf::pg;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg::frame::pg_rs_call_out;

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::keycols::cube::{
    ArrCandResC, CUBE_STRETCH_BLOCKS, CUBE_STRETCHES, CubeCandC, RowsPairC,
};

const CUBE_SET_SLOTS: usize = 1024;
const ROWS_CAP: usize = 1 << 16;
const ROWS_CELLS_LIM: u32 = 4096;
const ROWS_SLOTS: usize = 4 * (ROWS_CELLS_LIM as usize);
const ARR_SET_BITS: u32 = 19;
const ARR_SAMPLE_ROWS: usize = 4096;
const ARR_SAMPLE_ELEMS: u64 = 200_000;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID};

unsafe fn sample_row_mcxt(
    name: &'static core::ffi::CStr,
    small: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut HostMemCtx, SiftStatus> {
    let cur = unsafe { crate::abi::bm::sift_r3_mcxt_current() };
    let mut row_cx = ptr::null_mut();
    let st = unsafe {
        crate::leaf::segment_callbacks::sift_r3_mcxt_create(
            cur,
            name.as_ptr(),
            small,
            &mut row_cx,
            err,
        )
    };
    if st == SiftStatus::Ok {
        Ok(row_cx)
    } else {
        Err(st)
    }
}

unsafe fn open_heap_stretch(
    heap: *mut HostRel,
    s: usize,
    nst: usize,
    nblocks: u32,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, *mut c_void), SiftStatus> {
    let start = ((s as u64) * u64::from(nblocks) / (nst as u64)) as u32;
    let len = CUBE_STRETCH_BLOCKS.min(nblocks / (nst as u32));
    let (st, sc) = unsafe {
        pg::raw::heap_scan_begin(
            heap,
            core::ptr::null_mut(),
            u64::from(start),
            u64::from(len),
            true,
            err,
        )
    };
    if st == SiftStatus::Ok {
        Ok((sc.0, sc.1))
    } else {
        Err(st)
    }
}

unsafe fn sample_hash_hatt(
    heap: *mut HostRel,
    slot: *mut c_void,
    hatt: i16,
    err: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    let c = pg::checked(unsafe { pg::raw::slot_value(slot, i64::from(hatt), heap, err) })?;
    Ok(c)
}

unsafe fn close_heap_stretch(scan: *mut c_void, slot: *mut sift_abi::HostSlot) {
    let mut eb2 = SiftErrBuf::zeroed();
    unsafe { pg::raw::heap_scan_end(slot.cast(), scan, &mut eb2) };
}

pub(crate) unsafe fn sift_r3_kc_cube_sample(
    heap: *mut HostRel,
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
    let nst = CUBE_STRETCHES.min(nblocks.div_ceil(CUBE_STRETCH_BLOCKS) as usize);
    // SAFETY: valid out pointer.
    unsafe { *nst_out = nst as c_int };
    if nst == 0 || n <= 0 {
        return SiftStatus::Ok;
    }
    let lc = unsafe { pg::cube_group_limit() };
    let lim = lc as u32;
    let nu = n as usize;
    let mut sets = vec![0u64; nu * CUBE_SET_SLOTS];
    let mut seen = vec![0u32; nu];
    let row_cx = match unsafe { sample_row_mcxt(c"sift cube ranking row", true, err) } {
        Ok(cx) => cx,
        Err(st) => return st,
    };
    let mut out_st = SiftStatus::Ok;
    for s in 0..nst {
        let (scan, slot) = match unsafe { open_heap_stretch(heap, s, nst, nblocks, err) } {
            Ok(v) => v,
            Err(st) => {
                out_st = st;
                break;
            }
        };
        sets.fill(0);
        seen.fill(0);
        loop {
            let (st, nc) = unsafe { pg::raw::heap_scan_next(scan, slot, err) };
            out_st = st;
            if st != SiftStatus::Ok || nc == 0 {
                break;
            }
            let old = unsafe { crate::abi::bm::sift_r3_mcxt_switch(row_cx) };
            for i in 0..nu {
                if seen[i] > lim {
                    continue;
                }
                let h = match unsafe { sample_hash_hatt(heap, slot, (*cands.add(i)).hatt, err) } {
                    Ok(v) => v,
                    Err(st) => {
                        out_st = st;
                        break;
                    }
                };
                unsafe {
                    crate::root::scan_sample_exports::sift_rs_kc_cube_set_insert(
                        sets.as_mut_ptr().add(i * CUBE_SET_SLOTS),
                        CUBE_SET_SLOTS as u32,
                        &mut seen[i],
                        h,
                    );
                }
            }
            unsafe { crate::abi::bm::sift_r3_mcxt_switch(old) };
            let st_r = unsafe { crate::abi::bm::sift_r3_mcxt_reset(row_cx, err) };
            if out_st != SiftStatus::Ok {
                break;
            }
            if st_r != SiftStatus::Ok {
                out_st = st_r;
                break;
            }
        }
        unsafe { close_heap_stretch(scan, slot.cast()) };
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
    let _ = unsafe { crate::abi::bm::sift_r3_mcxt_delete(row_cx, &mut eb2) };
    out_st
}

pub(crate) unsafe fn sift_r3_kc_rows_sample(
    heap: *mut HostRel,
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
    let mut keys = vec![vec![0u64; ROWS_CAP]; mu];
    let mut tab = vec![0u64; ROWS_SLOTS];
    let row_cx = match unsafe { sample_row_mcxt(c"sift rows rollup row", true, err) } {
        Ok(cx) => cx,
        Err(st) => return st,
    };
    let mut out_st = SiftStatus::Ok;
    for s in 0..(nst as usize) {
        let (scan, slot) = match unsafe { open_heap_stretch(heap, s, nst as usize, nblocks, err) } {
            Ok(v) => v,
            Err(st) => {
                out_st = st;
                break;
            }
        };
        let mut rows = 0usize;
        while rows < ROWS_CAP {
            let (st, nc) = unsafe { pg::raw::heap_scan_next(scan, slot, err) };
            out_st = st;
            if st != SiftStatus::Ok || nc == 0 {
                break;
            }
            let old = unsafe { crate::abi::bm::sift_r3_mcxt_switch(row_cx) };
            for k in 0..mu {
                let h = match unsafe { sample_hash_hatt(heap, slot, (*cands.add(k)).hatt, err) } {
                    Ok(v) => v,
                    Err(st) => {
                        out_st = st;
                        break;
                    }
                };
                keys[k][rows] = h;
            }
            unsafe { crate::abi::bm::sift_r3_mcxt_switch(old) };
            let st_r = unsafe { crate::abi::bm::sift_r3_mcxt_reset(row_cx, err) };
            if out_st != SiftStatus::Ok {
                break;
            }
            if st_r != SiftStatus::Ok {
                out_st = st_r;
                break;
            }
            rows += 1;
        }

        let mut eb2 = SiftErrBuf::zeroed();
        // SAFETY: closes scan and drops slot.
        let _ = unsafe { pg::raw::heap_scan_end(slot, scan, &mut eb2).0 };
        if out_st != SiftStatus::Ok {
            break;
        }
        let limit = (rows as u32 / 10).min(ROWS_CELLS_LIM);
        for x in 0..mu {
            for y in (x + 1)..mu {
                let mut cells = 0u32;
                // SAFETY: counts pair cells in Rust.
                if unsafe {
                    crate::root::scan_sample_exports::sift_rs_kc_rows_pair_count(
                        keys[x].as_ptr(),
                        keys[y].as_ptr(),
                        rows as u32,
                        limit,
                        tab.as_mut_ptr(),
                        ROWS_SLOTS as u32,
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
    let _ = unsafe { crate::abi::bm::sift_r3_mcxt_delete(row_cx, &mut eb2) };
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
        let _ = crate::root::scan_sample_exports::sift_rs_kc_arr_set_add(
            ctx.slot,
            1u64 << ARR_SET_BITS,
            ctx.n,
            h,
        );
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn sample_arr_row(
    slot: *mut sift_abi::HostSlot,
    cands: *mut ArrCandResC,
    arrs: &mut [Vec<u64>],
    els: &mut [Vec<u64>],
    byvals: &[bool],
    row_cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: switches into `row_cx` for detoasting and restores before returning.
    let old = unsafe { crate::abi::bm::sift_r3_mcxt_switch(row_cx) };
    let mut out_st = SiftStatus::Ok;
    for k in 0..arrs.len() {
        // SAFETY: `cands[k]` valid.
        let cr = unsafe { &mut *cands.add(k) };
        cr.seen += 1;
        let mut el_ctx = ArrSetCtx {
            slot: els[k].as_mut_ptr(),
            n: &raw mut cr.distinct_els,
        };
        let (st, c) = unsafe {
            pg::raw::slot_values(
                slot.cast(),
                i64::from(cr.hatt),
                arr_el_add_cb as *mut c_void,
                (&raw const cr.distinct_els).cast_mut().cast(),
                ARR_SAMPLE_ELEMS,
                (&raw mut el_ctx).cast(),
                byvals[k],
                err,
            )
        };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        if c.1 {
            cr.rows += 1;
            cr.bytes += c.0;
            cr.elems += c.3;
            // SAFETY: updates distinct array hash set.
            unsafe {
                let _ = crate::root::scan_sample_exports::sift_rs_kc_arr_set_add(
                    arrs[k].as_mut_ptr(),
                    1u64 << ARR_SET_BITS,
                    &mut cr.distinct_arrs,
                    c.2,
                );
            }
        }
    }
    unsafe { crate::abi::bm::sift_r3_mcxt_switch(old) };
    let st_r = unsafe { crate::abi::bm::sift_r3_mcxt_reset(row_cx, err) };
    if out_st != SiftStatus::Ok {
        out_st
    } else {
        st_r
    }
}

pub(crate) unsafe fn sift_r3_kc_arr_sample(
    heap: *mut HostRel,
    index: *mut HostRel,
    sample: *const c_void,
    cands_out: *mut ArrCandResC,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (_, q0) = unsafe { crate::leaf::helpers::index_attribute(index, 0) };
    let indnkeyatts = q0.7 as c_int;
    let mut nblocks = 0u32;
    let st = unsafe { sift_r3_kc_heap_nblocks(heap, &mut nblocks, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let nst = CUBE_STRETCHES.min(nblocks.div_ceil(CUBE_STRETCH_BLOCKS) as usize);
    let mut arrs = Vec::<Vec<u64>>::new();
    let mut els = Vec::<Vec<u64>>::new();
    let mut byvals = Vec::<bool>::new();
    for i in 0..indnkeyatts {
        if arrs.len() >= 16 {
            break;
        }
        let (ty, q) = unsafe { crate::leaf::helpers::index_attribute(index, i64::from(i)) };
        let hatt = q.1 as i16;
        if hatt == 0 {
            continue;
        }
        let ac = crate::pg_value!(unsafe { pg::raw::col_is_array_type(u64::from(ty), q.4, err) });
        let elem = ac.0 as u32;
        if !ac.2 {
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
        byvals.push(ac.3);
        arrs.push(vec![0u64; 1usize << ARR_SET_BITS]);
        els.push(vec![0u64; 1usize << ARR_SET_BITS]);
    }
    // SAFETY: valid out pointer.
    unsafe { *n_out = arrs.len() as c_int };
    if arrs.is_empty() {
        return SiftStatus::Ok;
    }
    let row_cx = match unsafe { sample_row_mcxt(c"sift array sample row", false, err) } {
        Ok(cx) => cx,
        Err(st) => return st,
    };
    let mut out_st = SiftStatus::Ok;
    if !sample.is_null() {
        let (st, sc) = (sift_abi::SiftStatus::Ok, unsafe {
            pg::batch_rows(sample.cast_mut())
        });
        if st != SiftStatus::Ok {
            out_st = st;
        } else {
            let sample_nrows = sc as usize;
            let (st, slc) = unsafe { pg::raw::slot_new(heap, err) };
            if st != SiftStatus::Ok {
                out_st = st;
            } else {
                let slot = slc;
                let rows = sample_nrows.min(ARR_SAMPLE_ROWS);
                for r in 0..rows {
                    let idx = r as u64 * sample_nrows as u64 / rows as u64;
                    let (st, _) = unsafe { pg::raw::slot_store(sample.cast_mut(), idx, slot, err) };
                    if st != SiftStatus::Ok {
                        out_st = st;
                        break;
                    }
                    let st = unsafe {
                        sample_arr_row(
                            slot.cast(),
                            cands_out,
                            &mut arrs,
                            &mut els,
                            &byvals,
                            row_cx,
                            err,
                        )
                    };
                    if st != SiftStatus::Ok {
                        out_st = st;
                        break;
                    }
                }
                let mut eb2 = SiftErrBuf::zeroed();
                unsafe { pg::raw::slot_drop(slot, &mut eb2) };
            }
        }
    } else {
        for s in 0..nst {
            let (scan, slot) = match unsafe { open_heap_stretch(heap, s, nst, nblocks, err) } {
                Ok(v) => v,
                Err(st) => {
                    out_st = st;
                    break;
                }
            };
            for _ in 0..(ARR_SAMPLE_ROWS / nst) {
                let (st, nc) = unsafe { pg::raw::heap_scan_next(scan, slot, err) };
                out_st = st;
                if st != SiftStatus::Ok || nc == 0 {
                    break;
                }
                let st = unsafe {
                    sample_arr_row(
                        slot.cast(),
                        cands_out,
                        &mut arrs,
                        &mut els,
                        &byvals,
                        row_cx,
                        err,
                    )
                };
                if st != SiftStatus::Ok {
                    out_st = st;
                    break;
                }
            }
            unsafe { close_heap_stretch(scan, slot.cast()) };
            if out_st != SiftStatus::Ok {
                break;
            }
        }
    }
    let mut eb2 = SiftErrBuf::zeroed();
    let _ = unsafe { crate::abi::bm::sift_r3_mcxt_delete(row_cx, &mut eb2) };
    out_st
}

// =========================================================================
// Direct C-ABI exports (replacing C trampolines in `f1_pg_keycols.c`)
// =========================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn keycols_col_stats(
    heap: *mut HostRel,
    hatt: i16,
    ndistinct: *mut f64,
    corr: *mut f64,
    width: *mut i32,
) -> bool {
    // SAFETY: zero live Rust `Drop` values on stack across `pg_rs_call`.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |ok, eb| {
            sift_r3_kc_col_stats(heap, hatt, ndistinct, corr, width, ok, eb)
        })
    }
}

pub unsafe fn sift_col_scope_key(
    heap: *mut HostRel,
    index: *mut HostRel,
    build: bool,
) -> *const c_char {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_result_out(index, ptr::null(), |out| {
            crate::keycols::sift_rs_col_scope_key(heap, index, build, out)
        })
    }
}

pub unsafe fn sift_col_auto_keys(heap: *mut HostRel, index: *mut HostRel) -> bool {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_result_out(index, false, |out| {
            crate::keycols::sift_rs_col_auto_keys(heap, index, out)
        })
    }
}

pub unsafe fn sift_col_auto_keys_report(index: *mut HostRel) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            crate::keycols::report::sift_rs_col_auto_keys_report(index)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_auto_paths(
    heap: *mut HostRel,
    index: *mut HostRel,
    sample: *const c_void,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_result(index, || {
            crate::keycols::cube::sift_rs_col_auto_paths(heap, index, sample)
        })
    };
}

pub unsafe fn sift_col_auto_cube(heap: *mut HostRel, index: *mut HostRel) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_result(index, || {
            crate::keycols::cube::sift_rs_col_auto_cube(heap, index)
        })
    };
}

pub unsafe fn sift_col_auto_arrlen(index: *mut HostRel) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_result(index, || {
            crate::keycols::cube::sift_rs_col_auto_arrlen(index)
        })
    };
}

pub unsafe fn sift_col_auto_rows(heap: *mut HostRel, index: *mut HostRel) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_result(index, || {
            crate::keycols::cube::sift_rs_col_auto_rows(heap, index)
        })
    };
}

pub unsafe fn sift_col_group_reason(
    heap: *mut HostRel,
    index: *mut HostRel,
    name: *const c_char,
) -> *const c_char {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, ptr::null(), |out| {
            crate::keycols::gorder_point::sift_rs_col_group_reason(heap, index, name, out)
        })
    }
}

pub unsafe fn sift_col_auto_gorder(heap: *mut HostRel, index: *mut HostRel, layout: bool) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            crate::keycols::gorder_point::sift_rs_col_auto_gorder(heap, index, layout)
        })
    };
}

pub unsafe fn sift_col_auto_point(heap: *mut HostRel, index: *mut HostRel) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            crate::keycols::gorder_point::sift_rs_col_auto_point(heap, index)
        })
    };
}

pub unsafe fn sift_col_build_gap(heap: *mut HostRel, index: *mut HostRel) -> u32 {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_result_out(index, 0u32, |out| {
            crate::keycols::point_auto::sift_rs_col_build_gap(heap, index, out)
        })
    }
}
