use crate::leaves::granules;
use crate::{host::types::CAuxBudget, host::types::CSecInput, host::types::CTidHashBuild};
use crate::{host::types::CColIn, host::types::CGranuleDesc, host::types::CPartBuf};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_core::abi::CStringInfoData;
#[derive(Debug)]
pub struct SiftR3GpwMstatsFinishTryArgs<'a0, 'a1, 'a2> {
    pub ms: *mut c_void,
    pub dicts: *const *mut c_void,
    pub nc: c_int,
    pub ng: u32,
    pub nrows: u64,
    pub len_out: &'a0 mut u64,
    pub out: &'a1 mut *mut c_void,
    pub err: &'a2 mut SiftErrBuf,
}
#[inline]
pub unsafe fn sift_r3_gpw_mstats_finish_try(
    SiftR3GpwMstatsFinishTryArgs {
        ms,
        dicts,
        nc,
        ng,
        nrows,
        len_out,
        out,
        err,
    }: SiftR3GpwMstatsFinishTryArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        if !dicts.is_null() {
            for col in 0..nc {
                let d = *dicts.add(col as usize);
                if !d.is_null() {
                    let n = (*d.cast::<crate::host::types::CR3DictEnc>()).n;
                    crate::host::f2_store::sift_mstats_set_ndv_exact(ms.cast(), col, n);
                }
            }
        }
        let (mut c_p2, mut c_u2) = (core::ptr::null_mut(), 0u64);
        let st = granules::sift_cm_gpw_mstats_finish(
            ms,
            u64::from(ng),
            nrows,
            &mut c_p2,
            &mut c_u2,
            err,
        );
        if st == SiftStatus::Ok {
            *len_out = c_u2;
            *out = c_p2;
        }
        st
    }
}
#[derive(Debug)]
pub struct SiftR3GpwPreaggAddTryArgs<'a0, 'a1> {
    pub pa: *mut c_void,
    pub g: c_int,
    pub gcols: *const CColIn,
    pub cnt: c_int,
    pub dicts: *const *const c_void,
    pub gran_len: u64,
    pub ok_out: &'a0 mut bool,
    pub err: &'a1 mut SiftErrBuf,
}
#[inline]
pub unsafe fn sift_r3_gpw_preagg_add_try(
    SiftR3GpwPreaggAddTryArgs {
        pa,
        g,
        gcols,
        cnt,
        dicts,
        gran_len,
        ok_out,
        err,
    }: SiftR3GpwPreaggAddTryArgs<'_, '_>,
) -> SiftStatus {
    let mut c_res: bool = false;
    let c_i0: i64;
    let c_i1: i64;
    let c_p0: *mut c_void;
    let c_p1: *mut c_void;
    let c_p2: *mut c_void;
    (c_p0, c_p1, c_p2) = (pa, gcols.cast_mut().cast(), dicts.cast_mut().cast());
    (c_i0, c_i1) = (i64::from(g), i64::from(cnt));
    let st = unsafe {
        granules::sift_cm_gpw_preagg_add(c_p0, c_i0, c_p1, c_i1, c_p2, gran_len, &mut c_res, err)
    };
    if st == SiftStatus::Ok {
        *ok_out = c_res;
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_daymask_add_sec_try(
    dm: *mut *mut c_void,
    secs: *mut CSecInput,
    nsec: &mut c_int,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::host::f2_store::sift_daymask_add_section(dm.cast(), secs.cast(), nsec) };
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_r3_gpw_meta_minor_try(
    rel: *mut HostRel,
    out: &mut u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let c_b0: bool = false;
    let mut c_b1: bool = false;
    let mut c_u0 = 0u64;
    let st =
        unsafe { granules::sift_cm_gpw_meta_minor(c_b0, rel.cast(), &mut c_b1, &mut c_u0, err) };
    if st == SiftStatus::Ok {
        *out = c_u0 as u16;
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_allow_compact_vers_try(
    rel: *mut HostRel,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut c_b1: bool = false;
    let mut c_u0 = 0u64;
    let st =
        unsafe { granules::sift_cm_gpw_meta_minor(true, rel.cast(), &mut c_b1, &mut c_u0, err) };
    if st == SiftStatus::Ok {
        *out = c_b1;
    }
    st
}
#[derive(Debug)]
pub struct SiftR3GpwPointDirBuildTryArgs<'a0, 'a1, 'a2, 'a3> {
    pub rows: *const c_void,
    pub gstart: *const c_int,
    pub ng: c_int,
    pub gdata_len: u64,
    pub data_out: &'a0 mut *const c_void,
    pub len_out: &'a1 mut u64,
    pub ok: &'a2 mut bool,
    pub err: &'a3 mut SiftErrBuf,
}
#[inline]
pub unsafe fn sift_r3_gpw_point_dir_build_try(
    SiftR3GpwPointDirBuildTryArgs {
        rows,
        gstart,
        ng,
        gdata_len,
        data_out,
        len_out,
        ok,
        err,
    }: SiftR3GpwPointDirBuildTryArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let mut s = sift_pg_base::try_status!(value, crate::common::init_strinfo(err));
        let st = crate::guard::run_ffi(err, || {
            crate::host::f2_part::sift_rs_point_dir_build(
                rows,
                gstart,
                ng,
                gdata_len,
                (&raw mut s).cast(),
                ok,
            )
        });
        if st == SiftStatus::Ok {
            *data_out = s.data.cast();
            *len_out = s.len as u64;
        }
        st
    }
}
#[inline]
pub unsafe fn sift_r3_gpw_row_pack_build_try(
    rows: *const c_void,
    gdata_len: u64,
    data_out: &mut *const c_void,
    len_out: &mut u64,
    ok: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut s = sift_pg_base::try_status!(value, crate::common::init_strinfo(err));
        let st = crate::host::table::sift_rs_row_pack_build(
            rows.cast(),
            gdata_len,
            (&raw mut s).cast(),
            ok,
            err,
        );
        if st == SiftStatus::Ok {
            *data_out = s.data.cast();
            *len_out = s.len as u64;
        }
        st
    }
}
pub unsafe fn sift_r3_gpw_uniq_filter_sec_try(
    rel: *mut HostRel,
    rows: *const c_void,
    cx: *mut c_void,
    secs: *mut CSecInput,
    nsec: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rh = &*rows.cast::<crate::host::types::SiftRowsHeadC>();
        let mut uf = core::ptr::null_mut();
        let st = crate::guard::run_ffi(err, || {
            crate::host::f2_store::sift_rs_uniq_filter_begin(
                rel,
                rh.nrows as u64,
                cx.cast(),
                &mut uf,
            )
        });
        if st != SiftStatus::Ok || uf.is_null() {
            return st;
        }
        crate::try_status!(crate::guard::run_ffi(err, || {
            crate::host::f2_store::sift_rs_uniq_filter_add_cols(
                uf,
                rh.cols.cast(),
                rh.ncols,
                rh.nrows as u32,
            )
        }));
        let mut uf_len = 0u64;
        let uf_sec = crate::host::f2_store::sift_uniq_filter_finish(uf, &mut uf_len);
        if !uf_sec.is_null() && uf_len > 0 {
            crate::host::f2_part::sift_part_add_section(
                secs, nsec, 0x0217, 0, uf_sec, uf_len, false,
            );
        }
        SiftStatus::Ok
    }
}
#[inline]
pub unsafe fn sift_r3_gpw_encode_schema_init_try(
    sb: *mut CStringInfoData,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::pg_prim::sift_cpg_strinfo_init(sb.cast(), err) }
}
unsafe extern "C" {
    pub fn sift_r3_gpw_mstats_begin_try(
        nc: u16,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_mstats_granule_try(
        ms: *mut c_void,
        gcols: *const CColIn,
        nc: c_int,
        cnt: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_agg_totals_begin_try(
        nc: c_int,
        cols: *const CColIn,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_agg_totals_add_try(
        at: *mut c_void,
        g: u32,
        cnt: c_int,
        nc: c_int,
        gcols: *const CColIn,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_agg_totals_finish_try(
        at: *mut c_void,
        ng: u32,
        len_out: *mut u64,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_range_zone_types_try(
        rel: *mut sift_abi::HostRel,
        rows: *const c_void,
        out: *mut *const u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_derived_begin_try(
        rel: *mut sift_abi::HostRel,
        nc: c_int,
        rows: *const c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_derived_add_try(
        dl: *mut c_void,
        g: c_int,
        gcols: *const CColIn,
        cnt: c_int,
        dicts: *const *const c_void,
        gran_len: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_derived_finish_try(
        dl: *mut c_void,
        ng: c_int,
        len_out: *mut u64,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_preagg_finish_try(
        pa: *mut c_void,
        len_out: *mut u64,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_key_marks_begin_try(
        cols: *const CColIn,
        sc: *const u16,
        sf: *const u8,
        ns: c_int,
        rel: *mut sift_abi::HostRel,
        in_mem: bool,
        tcol0: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_key_marks_add_try(
        m: *mut c_void,
        gcols: *const CColIn,
        cnt: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_key_marks_finish_try(
        m: *mut c_void,
        cap_bytes: u64,
        ng: c_int,
        len_out: *mut u64,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_daymask_add_try(
        dm: *mut c_void,
        col: *const CColIn,
        cnt: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_vers_maybe_compact_try(
        allow: bool,
        vers: *mut CPartBuf,
        fmt21_flags: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_skip_join_try(
        rel: *mut sift_abi::HostRel,
        src: *const *mut c_void,
        n: c_int,
        aux: *mut CAuxBudget,
        out_buf: *mut CPartBuf,
        ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_tid_hash_build_try(
        rows: *const c_void,
        level: u16,
        gstart: *const c_int,
        ng: c_int,
        has_rpack: bool,
        len_out: *mut u64,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_tid_hash_begin_try(
        b: *mut CTidHashBuild,
        nrows: u64,
        ng: u32,
        len_out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_tid_hash_add_try(
        b: *mut CTidHashBuild,
        tids: *const u64,
        nrows: u16,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_tid_hash_end_try(
        b: *mut CTidHashBuild,
        dir: *const CGranuleDesc,
        ng: u32,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
unsafe extern "C" {
    pub fn sift_r3_gpw_preagg_begin_for_rows_try(
        rel: *mut sift_abi::HostRel,
        rows: *const c_void,
        dicts: *const *const c_void,
        gstart: *const c_int,
        ng: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_daymask_begin_try(
        rel: *mut sift_abi::HostRel,
        tcol0: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_kll_build_sec_try(
        cx: *mut c_void,
        rows: *const c_void,
        seed: u64,
        aux: *mut CAuxBudget,
        secs: *mut CSecInput,
        nsec: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
