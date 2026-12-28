use super::*;
use core::ffi::c_void;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_sql(fcinfo: *mut sift_abi::HostCallInfo, which: i32) -> u64 {
    pg_call_val(|| dispatch_sql(fcinfo, which))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_return_i64_row(
    fcinfo: *mut sift_abi::HostCallInfo,
    vals: *const i64,
    n: c_int,
) -> u64 {
    pg_call_val(|| {
        let sl = unsafe { core::slice::from_raw_parts(vals, n.max(0) as usize) };
        return_i64_row_rs(fcinfo, sl)
    })
}
pub unsafe fn sift_test_lookup_reverse_cubes(pa: *mut c_void, _ng: u32) {
    unsafe { (*pa.cast::<crate::shared::CPreaggBuild>()).reverse_dims = true };
}
pub(crate) fn sift_host_derived_test_add_pages_records(pages: u64, records: u64) {
    sift_pdl_note_reads(pages as usize, records as usize);
}
pub(crate) unsafe fn sift_host_derived_test_track_retired(
    part_cx: *mut sift_abi::HostMemCtx,
    live: *mut u64,
) {
    pg_call(|| {
        sift_pdl_pg_palloc_object(part_cx.cast(), live.cast())?;
        unsafe {
            *live += 1;
            if *live > sift_retired_peak {
                sift_retired_peak = *live;
            }
        }
        Ok(())
    });
}
pub(crate) struct SiftHostTestListEmitCellArgs {
    pub(crate) rsi: *mut sift_abi::handles::ReturnSetInfo,
    pub(crate) p0: *const c_char,
    pub(crate) l0: u32,
    pub(crate) n0: bool,
    pub(crate) p1: *const c_char,
    pub(crate) l1: u32,
    pub(crate) n1: bool,
    pub(crate) fact_cnt: i64,
    pub(crate) has_meas: bool,
    pub(crate) fsum: f64,
    pub(crate) has_bins: bool,
    pub(crate) bins: *const u32,
    pub(crate) current: bool,
    pub(crate) is_enum: bool,
}
pub(crate) unsafe fn sift_host_test_list_emit_cell(
    SiftHostTestListEmitCellArgs {
        rsi,
        p0,
        l0,
        n0,
        p1,
        l1,
        n1,
        fact_cnt,
        has_meas,
        fsum,
        has_bins,
        bins,
        current,
        is_enum,
    }: SiftHostTestListEmitCellArgs,
) {
    pg_call(|| {
        let mut v = [0u64; 7];
        let n = [n0, false, !has_meas, !has_bins, false, false, n1];
        if !n0 {
            let t = sift_pdl_pg_test_text(i64::from(l0), p0.cast_mut().cast())?;
            v[0] = t;
        }
        if !n1 {
            let t = sift_pdl_pg_test_text(i64::from(l1), p1.cast_mut().cast())?;
            v[6] = t;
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
            let arr = sift_pdl_pg_construct_array_builtin(
                SIFT_PAG_NBINS as i64,
                bv.as_mut_ptr().cast(),
                u64::from(PDL_INT4OID),
            )?;
            v[3] = arr;
        }
        v[4] = u64::from(current);
        v[5] = u64::from(is_enum);
        f2t_srf_put_rs(rsi, &v, &n)
    });
}
pub(crate) unsafe fn sift_host_test_list_emit_cube(
    rsi: *mut sift_abi::handles::ReturnSetInfo,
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
pub(crate) unsafe fn sift_host_rel_is_derived(rel: *mut sift_abi::HostRel) -> bool {
    unsafe { sift_am_oid_is_derived(rel_am(rel.cast())) }
}
pub(crate) fn sift_host_test_nan_add(is_f4: bool, a: f64, b: f64) -> f64 {
    pg_call_val(|| {
        let pa = sift_pdl_pg_f4_datum_wide(a.to_bits(), b.to_bits(), u64::from(is_f4))?;
        Ok(f64::from_bits(pa))
    })
}
pub(crate) fn sift_pag_date_month_rs(days: i32) -> i32 {
    sift_pdl_date_month(days as isize as usize)
}
