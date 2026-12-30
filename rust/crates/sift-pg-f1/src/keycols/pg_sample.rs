use crate::keycols::cube::{
    ArrCandResC, CUBE_STRETCH_BLOCKS, CUBE_STRETCHES, CubeCandC, RowsPairC,
};
use crate::keycols::pg::*;
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result;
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
) -> Result<*mut HostMemCtx, SiftError> {
    unsafe {
        let cur = crate::abi::bm::sift_r3_mcxt_current();
        crate::common::host_out(ptr::null_mut(), |row_cx, err| {
            crate::leaf::segment_callbacks::sift_r3_mcxt_create(
                cur,
                name.as_ptr(),
                small,
                row_cx,
                err,
            )
        })
    }
}
unsafe fn open_heap_stretch(
    heap: *mut HostRel,
    s: usize,
    nst: usize,
    nblocks: u32,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let start = ((s as u64) * u64::from(nblocks) / (nst as u64)) as u32;
    let len = CUBE_STRETCH_BLOCKS.min(nblocks / (nst as u32));
    let sc = pg::run(|err| unsafe {
        pg::raw::heap_scan_begin(
            heap,
            core::ptr::null_mut(),
            u64::from(start),
            u64::from(len),
            true,
            err,
        )
    })?;
    Ok((sc.0.cast(), sc.1))
}
unsafe fn sample_hash_hatt(
    heap: *mut HostRel,
    slot: *mut sift_abi::HostSlot,
    hatt: i16,
) -> Result<u64, SiftError> {
    pg::run(|err| unsafe { pg::raw::slot_value(slot, i64::from(hatt), heap, err) })
}
unsafe fn close_heap_stretch(scan: *mut sift_abi::HostIndexScan, slot: *mut sift_abi::HostSlot) {
    let mut eb2 = SiftErrBuf::default();
    unsafe { pg::raw::heap_scan_end(slot.cast(), scan.cast(), &mut eb2) };
}
pub(crate) unsafe fn sift_r3_kc_cube_sample(
    heap: *mut HostRel,
    cands: *mut CubeCandC,
    n: c_int,
) -> Result<c_int, SiftError> {
    unsafe {
        let nblocks = sift_r3_kc_heap_nblocks(heap)?;
        let nst = CUBE_STRETCHES.min(nblocks.div_ceil(CUBE_STRETCH_BLOCKS) as usize);
        if nst == 0 || n <= 0 {
            return Ok(nst as c_int);
        }
        let lc = pg::cube_group_limit();
        let (lim, nu) = (lc as u32, n as usize);
        let mut sets = vec![0u64; nu * CUBE_SET_SLOTS];
        let mut seen = vec![0u32; nu];
        let row_cx = sample_row_mcxt(c"sift cube ranking row", true)?;
        let res = (|| -> Result<(), SiftError> {
            for s in 0..nst {
                let (scan, slot) = open_heap_stretch(heap, s, nst, nblocks)?;
                sets.fill(0);
                seen.fill(0);
                let step = (|| -> Result<(), SiftError> {
                    loop {
                        let nc =
                            pg::run(|err| pg::raw::heap_scan_next(scan.cast(), slot.cast(), err))?;
                        if nc == 0 {
                            break;
                        }
                        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(row_cx);
                        let row_res = (|| -> Result<(), SiftError> {
                            for i in 0..nu {
                                if seen[i] > lim {
                                    continue;
                                }
                                let h = sample_hash_hatt(heap, slot.cast(), (*cands.add(i)).hatt)?;
                                crate::root::scan_sample_exports::sift_rs_kc_cube_set_insert(
                                    sets.as_mut_ptr().add(i * CUBE_SET_SLOTS),
                                    CUBE_SET_SLOTS as u32,
                                    &mut seen[i],
                                    h,
                                );
                            }
                            Ok(())
                        })();
                        drop(_old_mcxt);
                        let reset_res = sift_pg_base::guard::call_host(|err| {
                            crate::abi::bm::sift_r3_mcxt_reset(row_cx, err)
                        });
                        row_res?;
                        reset_res?;
                    }
                    Ok(())
                })();
                close_heap_stretch(scan.cast(), slot.cast());
                step?;
                for i in 0..nu {
                    (*cands.add(i)).fit += u32::from(seen[i] <= lim);
                    (*cands.add(i)).groups += u64::from(seen[i]);
                }
            }
            Ok(())
        })();
        let mut eb2 = SiftErrBuf::default();
        let _ = crate::abi::bm::sift_r3_mcxt_delete(row_cx, &mut eb2);
        res?;
        Ok(nst as c_int)
    }
}
pub(crate) unsafe fn sift_r3_kc_rows_sample(
    heap: *mut HostRel,
    cands: *const CubeCandC,
    m: c_int,
    nst: c_int,
    pr_out: *mut RowsPairC,
) -> Result<(), SiftError> {
    unsafe {
        let nblocks = sift_r3_kc_heap_nblocks(heap)?;
        if m <= 0 || nst <= 0 {
            return Ok(());
        }
        let mu = m as usize;
        let mut keys = vec![vec![0u64; ROWS_CAP]; mu];
        let mut tab = vec![0u64; ROWS_SLOTS];
        let row_cx = sample_row_mcxt(c"sift rows rollup row", true)?;
        let res = (|| -> Result<(), SiftError> {
            for s in 0..(nst as usize) {
                let (scan, slot) = open_heap_stretch(heap, s, nst as usize, nblocks)?;
                let mut rows = 0usize;
                let step = (|| -> Result<(), SiftError> {
                    for _ in 0..ROWS_CAP {
                        let nc =
                            pg::run(|err| pg::raw::heap_scan_next(scan.cast(), slot.cast(), err))?;
                        if nc == 0 {
                            break;
                        }
                        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(row_cx);
                        let row_res = (|| -> Result<(), SiftError> {
                            for k in 0..mu {
                                keys[k][rows] =
                                    sample_hash_hatt(heap, slot.cast(), (*cands.add(k)).hatt)?;
                            }
                            Ok(())
                        })();
                        drop(_old_mcxt);
                        let reset_res = sift_pg_base::guard::call_host(|err| {
                            crate::abi::bm::sift_r3_mcxt_reset(row_cx, err)
                        });
                        row_res?;
                        reset_res?;
                        rows += 1;
                    }
                    Ok(())
                })();
                close_heap_stretch(scan.cast(), slot.cast());
                step?;
                let limit = (rows as u32 / 10).min(ROWS_CELLS_LIM);
                for x in 0..mu {
                    for y in (x + 1)..mu {
                        let mut cells = 0u32;
                        if crate::root::scan_sample_exports::sift_rs_kc_rows_pair_count(
                            opt_slice(keys[x].as_ptr(), rows),
                            opt_slice(keys[y].as_ptr(), rows),
                            limit,
                            opt_slice_mut(tab.as_mut_ptr(), ROWS_SLOTS),
                            ROWS_SLOTS as u32,
                            &mut cells,
                        ) {
                            (*pr_out.add(x * mu + y)).ok += 1;
                            (*pr_out.add(x * mu + y)).cells += u64::from(cells);
                        }
                    }
                }
            }
            Ok(())
        })();
        let mut eb2 = SiftErrBuf::default();
        let _ = crate::abi::bm::sift_r3_mcxt_delete(row_cx, &mut eb2);
        res
    }
}
struct ArrSetCtx {
    slot: *mut u64,
    n: *mut u64,
}
unsafe extern "C" fn arr_el_add_cb(arg: *mut c_void, h: u64) {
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
unsafe fn sample_arr_row(
    slot: *mut sift_abi::HostSlot,
    cands: *mut ArrCandResC,
    arrs: &mut [Vec<u64>],
    els: &mut [Vec<u64>],
    byvals: &[bool],
    row_cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(row_cx);
        let row_res = (|| -> Result<(), SiftError> {
            for k in 0..arrs.len() {
                let cr = &mut *cands.add(k);
                cr.seen += 1;
                let mut el_ctx = ArrSetCtx {
                    slot: els[k].as_mut_ptr(),
                    n: &raw mut cr.distinct_els,
                };
                let c = pg::run(|err| {
                    pg::raw::slot_values(
                        slot.cast(),
                        i64::from(cr.hatt),
                        (arr_el_add_cb as *mut u8).cast(),
                        (&raw const cr.distinct_els).cast_mut().cast(),
                        ARR_SAMPLE_ELEMS,
                        (&raw mut el_ctx).cast(),
                        byvals[k],
                        err,
                    )
                })?;
                if c.1 {
                    cr.rows += 1;
                    cr.bytes += c.0;
                    cr.elems += c.3;
                    let _ = crate::root::scan_sample_exports::sift_rs_kc_arr_set_add(
                        arrs[k].as_mut_ptr(),
                        1u64 << ARR_SET_BITS,
                        &mut cr.distinct_arrs,
                        c.2,
                    );
                }
            }
            Ok(())
        })();
        drop(_old_mcxt);
        let reset_res =
            sift_pg_base::guard::call_host(|err| crate::abi::bm::sift_r3_mcxt_reset(row_cx, err));
        row_res?;
        reset_res
    }
}
pub(crate) unsafe fn sift_r3_kc_arr_sample(
    heap: *mut HostRel,
    index: *mut HostRel,
    sample: *const c_void,
    cands_out: *mut ArrCandResC,
) -> Result<c_int, SiftError> {
    unsafe {
        let (_, q0) = crate::leaf::helpers::index_attribute(index, 0);
        let indnkeyatts = q0.7 as i32;
        let nblocks = sift_r3_kc_heap_nblocks(heap)?;
        let nst = CUBE_STRETCHES.min(nblocks.div_ceil(CUBE_STRETCH_BLOCKS) as usize);
        let mut arrs = Vec::<Vec<u64>>::new();
        let mut els = Vec::<Vec<u64>>::new();
        let mut byvals = Vec::<bool>::new();
        for i in 0..indnkeyatts {
            if arrs.len() >= 16 {
                break;
            }
            let (ty, q) = crate::leaf::helpers::index_attribute(index, i64::from(i));
            let hatt = q.1 as i16;
            if hatt == 0 {
                continue;
            }
            let ac = pg::run(|err| pg::raw::col_is_array_type(u64::from(ty), q.4.cast(), err))?;
            let elem = ac.0 as u32;
            if !ac.2 {
                continue;
            }
            let k = arrs.len();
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
            byvals.push(ac.3);
            arrs.push(vec![0u64; 1usize << ARR_SET_BITS]);
            els.push(vec![0u64; 1usize << ARR_SET_BITS]);
        }
        let n = arrs.len() as c_int;
        if arrs.is_empty() {
            return Ok(0);
        }
        let row_cx = sample_row_mcxt(c"sift array sample row", false)?;
        let res = (|| -> Result<(), SiftError> {
            if !sample.is_null() {
                let sample_nrows = pg::batch_rows(sample.cast_mut().cast()) as usize;
                let slot = pg::run(|err| pg::raw::slot_new(heap, err))?;
                let rows = sample_nrows.min(ARR_SAMPLE_ROWS);
                let step = (|| -> Result<(), SiftError> {
                    for r in 0..rows {
                        let idx = r as u64 * sample_nrows as u64 / rows as u64;
                        pg::run(|err| {
                            pg::raw::slot_store(sample.cast_mut().cast(), idx, slot, err)
                        })?;
                        sample_arr_row(
                            slot.cast(),
                            cands_out,
                            &mut arrs,
                            &mut els,
                            &byvals,
                            row_cx,
                        )?;
                    }
                    Ok(())
                })();
                let mut eb2 = SiftErrBuf::default();
                pg::raw::slot_drop(slot, &mut eb2);
                step?;
            } else {
                for s in 0..nst {
                    let (scan, slot) = open_heap_stretch(heap, s, nst, nblocks)?;
                    let step = (|| -> Result<(), SiftError> {
                        for _ in 0..(ARR_SAMPLE_ROWS / nst) {
                            let nc = pg::run(|err| {
                                pg::raw::heap_scan_next(scan.cast(), slot.cast(), err)
                            })?;
                            if nc == 0 {
                                break;
                            }
                            sample_arr_row(
                                slot.cast(),
                                cands_out,
                                &mut arrs,
                                &mut els,
                                &byvals,
                                row_cx,
                            )?;
                        }
                        Ok(())
                    })();
                    close_heap_stretch(scan.cast(), slot.cast());
                    step?;
                }
            }
            Ok(())
        })();
        let mut eb2 = SiftErrBuf::default();
        let _ = crate::abi::bm::sift_r3_mcxt_delete(row_cx, &mut eb2);
        res?;
        Ok(n)
    }
}
pub unsafe extern "C" fn keycols_col_stats(
    heap: *mut HostRel,
    hatt: i16,
    ndistinct: *mut f64,
    corr: *mut f64,
    width: *mut i32,
) -> bool {
    unsafe {
        pg_global::result_out(false, |ok| {
            if let Some((nd, c, w)) = sift_r3_kc_col_stats(heap, hatt)? {
                *ndistinct = nd;
                *corr = c;
                *width = w;
                *ok = true;
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_auto_paths(
    heap: *mut HostRel,
    index: *mut HostRel,
    sample: *const sift_abi::handles::SiftColSample,
) {
    unsafe {
        pg_result(index, || {
            crate::keycols::cube::sift_rs_col_auto_paths(heap, index, sample.cast())
        })
    };
}
