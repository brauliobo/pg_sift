//! Split submodule of `pdl_pg::test_sql`.

use super::*;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_sql(fcinfo: *mut c_void, which: i32) -> u64 {
    pg_call_val(|| dispatch_sql(fcinfo, which))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_return_i64_row(
    fcinfo: *mut c_void,
    vals: *const i64,
    n: c_int,
) -> u64 {
    pg_call_val(|| {
        let sl = unsafe { core::slice::from_raw_parts(vals, n.max(0) as usize) };
        return_i64_row_rs(fcinfo, sl)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_derived_read_state(
    relid: u32,
    ledger: *mut SiftDerivedLedger,
    levels_out: *mut c_int,
    nleaves_out: *mut c_int,
) {
    pg_call(|| {
        read_derived_state(
            relid,
            unsafe { &mut *ledger },
            unsafe { &mut *levels_out },
            unsafe { &mut *nleaves_out },
        )
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_lookup_reverse_cubes(pa: *mut c_void, _ng: u32) {
    // SAFETY: `pa` is a valid `SiftPreaggBuild` pointer.
    unsafe {
        (*pa.cast::<crate::r3_f2_pc_ffi::preagg_v2_stage::CPreaggBuild>()).reverse_dims = true;
    }
}

pub(crate) unsafe fn sift_host_derived_test_add_pages_records(pages: u64, records: u64) {
    qc(
        0,
        pages as usize as *const c_void,
        records as usize as *const c_void,
        3,
    );
}

pub(crate) unsafe fn sift_host_derived_test_track_retired(part_cx: *mut c_void, live: *mut u64) {
    pg_call(|| {
        let a = call_c(9, &[part_cx, live.cast()], &[], &[0])?;
        unsafe {
            *live += 1;
            if *live > sift_retired_peak {
                sift_retired_peak = *live;
            }
        }
        Ok(())
    });
}

pub(crate) unsafe fn sift_host_test_list_emit_cell(
    rsi: *mut c_void,
    p0: *const c_char,
    l0: u32,
    n0: bool,
    p1: *const c_char,
    l1: u32,
    n1: bool,
    fact_cnt: i64,
    has_meas: bool,
    fsum: f64,
    has_bins: bool,
    bins: *const u32,
    current: bool,
    is_enum: bool,
) {
    pg_call(|| {
        let mut v = [0u64; 7];
        let n = [n0, false, !has_meas, !has_bins, false, false, n1];
        if !n0 {
            let t = call_c(9, &[p0.cast_mut().cast()], &[], &[17, i64::from(l0)])?;
            v[0] = t.u[0];
        }
        if !n1 {
            let t = call_c(9, &[p1.cast_mut().cast()], &[], &[17, i64::from(l1)])?;
            v[6] = t.u[0];
        }
        v[1] = fact_cnt as u64;
        if has_meas {
            v[2] = fsum.to_bits();
        }
        if has_bins {
            let mut bv = [0u64; SIFT_PAG_NBINS];
            for i in 0..SIFT_PAG_NBINS {
                bv[i] = u64::from(unsafe { *bins.add(i) });
            }
            let arr = call_c(
                9,
                &[bv.as_mut_ptr().cast()],
                &[u64::from(PDL_INT4OID)],
                &[16, SIFT_PAG_NBINS as i64],
            )?;
            v[3] = arr.u[0];
        }
        v[4] = u64::from(current);
        v[5] = u64::from(is_enum);
        f2t_srf_put_rs(rsi, &v, &n)
    });
}

pub(crate) unsafe fn sift_host_test_list_emit_cube(
    rsi: *mut c_void,
    part_gen: i64,
    ng: i32,
    covered: i32,
    ok: bool,
    preagg_len: i64,
) {
    pg_call(|| {
        let v = [
            part_gen as u64,
            ng as u32 as u64,
            covered as u32 as u64,
            u64::from(ok),
            preagg_len as u64,
        ];
        f2t_srf_put_rs(rsi, &v, &[false; 5])
    });
}

pub(crate) unsafe fn sift_host_rel_is_derived(rel: *mut c_void) -> bool {
    unsafe { sift_am_oid_is_derived(rel_am(rel)) }
}

pub(crate) unsafe fn sift_host_test_nan_add(is_f4: bool, a: f64, b: f64) -> f64 {
    pg_call_val(|| {
        let pa = call_c(9, &[], &[a.to_bits(), b.to_bits(), u64::from(is_f4)], &[25])?;
        Ok(f64::from_bits(pa.u[3]))
    })
}

pub(crate) unsafe fn sift_pag_date_month_rs(days: i32) -> i32 {
    qc(0, days as isize as usize as *const c_void, ptr::null(), 11) as i32
}
