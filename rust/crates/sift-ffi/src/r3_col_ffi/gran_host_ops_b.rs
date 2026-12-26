//! Flat Rust host-op wrappers for `src/host_pg/col_misc_gran_pg.c` (part write-stream ops, part B).

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{CColIn, CGranuleDesc, CPartBuf};
use crate::f2d_storage_ffi::granule_abi::CStringInfoData;
use crate::r3_col_ffi::gran_host::gran_op;
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{CAuxBudget, CSecInput, CTidHashBuild};

#[inline]
pub unsafe fn sift_r3_gpw_mstats_begin_try(
    nc: u16,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(nc);
    let st = unsafe { gran_op(65, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[0] };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_mstats_granule_try(
    ms: *mut c_void,
    gcols: *const CColIn,
    nc: c_int,
    cnt: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, ms)
        .p(1, gcols.cast_mut().cast())
        .i(0, i64::from(nc))
        .i(1, i64::from(cnt));
    unsafe { gran_op(66, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_mstats_finish_try(
    ms: *mut c_void,
    dicts: *const *mut c_void,
    nc: c_int,
    ng: u32,
    nrows: u64,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !dicts.is_null() {
        for col in 0..nc {
            let d = unsafe { *dicts.add(col as usize) };
            if !d.is_null() {
                let n = unsafe { (*d.cast::<crate::r3_f2_gp_ffi::granule_abi::CR3DictEnc>()).n };
                unsafe {
                    crate::f2_storage::mstats_build::sift_mstats_set_ndv_exact(ms.cast(), col, n)
                };
            }
        }
    }
    let mut c = CpgCall::default().p(0, ms).u(0, u64::from(ng)).u(1, nrows);
    let st = unsafe { gran_op(67, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *len_out = c.u[2];
            *out = c.p[2];
        }
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_agg_totals_begin_try(
    nc: c_int,
    cols: *const CColIn,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, cols.cast_mut().cast())
        .i(0, i64::from(nc));
    let st = unsafe { gran_op(68, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[1] };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_agg_totals_add_try(
    at: *mut c_void,
    g: u32,
    cnt: c_int,
    nc: c_int,
    gcols: *const CColIn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, at)
        .p(1, gcols.cast_mut().cast())
        .u(0, u64::from(g))
        .i(0, i64::from(cnt))
        .i(1, i64::from(nc));
    unsafe { gran_op(69, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_agg_totals_finish_try(
    at: *mut c_void,
    ng: u32,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().p(0, at).u(0, u64::from(ng));
    let st = unsafe { gran_op(70, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *len_out = c.u[1];
            *out = c.p[1];
        }
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_range_zone_types_try(
    rel: *mut c_void,
    rows: *const c_void,
    out: *mut *const u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().p(0, rel).p(1, rows.cast_mut());
    let st = unsafe { gran_op(71, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[2].cast() };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_derived_begin_try(
    rel: *mut c_void,
    nc: c_int,
    rows: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, rel)
        .p(1, rows.cast_mut())
        .i(0, i64::from(nc));
    let st = unsafe { gran_op(72, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[2] };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_derived_add_try(
    dl: *mut c_void,
    g: c_int,
    gcols: *const CColIn,
    cnt: c_int,
    dicts: *const *const c_void,
    gran_len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, dl)
        .p(1, gcols.cast_mut().cast())
        .p(2, dicts.cast_mut().cast())
        .i(0, i64::from(g))
        .i(1, i64::from(cnt))
        .u(0, gran_len);
    unsafe { gran_op(73, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_derived_finish_try(
    dl: *mut c_void,
    ng: c_int,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().p(0, dl).i(0, i64::from(ng));
    let st = unsafe { gran_op(74, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *len_out = c.u[0];
            *out = c.p[1];
        }
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_preagg_begin_for_rows_try(
    rel: *mut c_void,
    rows: *const c_void,
    dicts: *const *const c_void,
    gstart: *const c_int,
    ng: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, rel)
        .p(1, rows.cast_mut())
        .p(2, dicts.cast_mut().cast())
        .p(3, gstart.cast_mut().cast())
        .i(0, i64::from(ng));
    let st = unsafe { gran_op(75, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[4] };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_preagg_add_try(
    pa: *mut c_void,
    g: c_int,
    gcols: *const CColIn,
    cnt: c_int,
    dicts: *const *const c_void,
    gran_len: u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, pa)
        .p(1, gcols.cast_mut().cast())
        .p(2, dicts.cast_mut().cast())
        .i(0, i64::from(g))
        .i(1, i64::from(cnt))
        .u(0, gran_len);
    let st = unsafe { gran_op(76, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = c.b[0] };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_preagg_finish_try(
    pa: *mut c_void,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = pa;
    let st = unsafe { gran_op(77, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *len_out = c.u[0];
            *out = c.p[1];
        }
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_key_marks_begin_try(
    cols: *const CColIn,
    sc: *const u16,
    sf: *const u8,
    ns: c_int,
    rel: *mut c_void,
    in_mem: bool,
    tcol0: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, cols.cast_mut().cast())
        .p(1, sc.cast_mut().cast())
        .p(2, sf.cast_mut().cast())
        .p(3, rel)
        .i(0, i64::from(ns))
        .i(1, i64::from(tcol0))
        .b(0, in_mem);
    let st = unsafe { gran_op(78, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[4] };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_key_marks_add_try(
    m: *mut c_void,
    gcols: *const CColIn,
    cnt: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, m)
        .p(1, gcols.cast_mut().cast())
        .i(0, i64::from(cnt));
    unsafe { gran_op(79, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_key_marks_finish_try(
    m: *mut c_void,
    cap_bytes: u64,
    ng: c_int,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, m)
        .u(0, cap_bytes)
        .i(0, i64::from(ng));
    let st = unsafe { gran_op(80, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *len_out = c.u[1];
            *out = c.p[1];
        }
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_daymask_begin_try(
    rel: *mut c_void,
    tcol0: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().p(0, rel).i(0, i64::from(tcol0));
    let st = unsafe { gran_op(81, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[1] };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_daymask_add_try(
    dm: *mut c_void,
    col: *const CColIn,
    cnt: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, dm)
        .p(1, col.cast_mut().cast())
        .i(0, i64::from(cnt));
    unsafe { gran_op(82, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_daymask_add_sec_try(
    dm: *mut *mut c_void,
    secs: *mut CSecInput,
    nsec: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2_storage::daymask::sift_daymask_add_section(dm.cast(), secs.cast(), nsec) };
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_r3_gpw_meta_minor_try(
    rel: *mut c_void,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = rel;
    let st = unsafe { gran_op(84, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as u16 };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_allow_compact_vers_try(
    rel: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().p(0, rel).b(0, true);
    let st = unsafe { gran_op(84, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.b[1] };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_vers_maybe_compact_try(
    allow: bool,
    vers: *mut CPartBuf,
    fmt21_flags: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .b(0, allow)
        .p(0, vers.cast())
        .p(1, fmt21_flags.cast());
    unsafe { gran_op(85, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_skip_join_try(
    rel: *mut c_void,
    src: *const *mut c_void,
    n: c_int,
    aux: *mut CAuxBudget,
    out_buf: *mut CPartBuf,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, rel)
        .p(1, src.cast_mut().cast())
        .p(2, aux.cast())
        .p(3, out_buf.cast())
        .i(0, i64::from(n));
    let st = unsafe { gran_op(86, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok = c.b[0] };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_point_dir_build_try(
    rows: *const c_void,
    gstart: *const c_int,
    ng: c_int,
    gdata_len: u64,
    data_out: *mut *const c_void,
    len_out: *mut u64,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut s = CStringInfoData {
        data: core::ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    let st = unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_strinfo_init((&raw mut s).cast(), err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let st = unsafe {
        crate::f2d_storage_ffi::point_dir_ffi::sift_rs_point_dir_build(
            rows,
            gstart,
            ng,
            gdata_len,
            (&raw mut s).cast(),
            ok,
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe {
            *data_out = s.data.cast();
            *len_out = s.len as u64;
        }
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_row_pack_build_try(
    rows: *const c_void,
    gdata_len: u64,
    data_out: *mut *const c_void,
    len_out: *mut u64,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut s = CStringInfoData {
        data: core::ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    let st = unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_strinfo_init((&raw mut s).cast(), err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let st = unsafe {
        crate::am_table_ffi::table_row_pack::sift_rs_row_pack_build(
            rows.cast(),
            gdata_len,
            (&raw mut s).cast(),
            ok,
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe {
            *data_out = s.data.cast();
            *len_out = s.len as u64;
        }
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_tid_hash_build_try(
    rows: *const c_void,
    level: u16,
    gstart: *const c_int,
    ng: c_int,
    has_rpack: bool,
    len_out: *mut u64,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, rows.cast_mut())
        .p(1, gstart.cast_mut().cast())
        .u(0, u64::from(level))
        .i(0, i64::from(ng))
        .i(2, 0)
        .b(0, has_rpack);
    let st = unsafe { gran_op(88, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *len_out = c.u[1];
            *out = c.p[2].cast();
        }
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_tid_hash_begin_try(
    b: *mut CTidHashBuild,
    nrows: u64,
    ng: u32,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, b.cast())
        .u(0, nrows)
        .u(1, u64::from(ng))
        .i(2, 1);
    let st = unsafe { gran_op(88, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *len_out = c.u[2] };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_tid_hash_add_try(
    b: *mut CTidHashBuild,
    tids: *const u64,
    nrows: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, b.cast())
        .p(1, tids.cast_mut().cast())
        .u(0, u64::from(nrows))
        .i(2, 2);
    unsafe { gran_op(88, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_tid_hash_end_try(
    b: *mut CTidHashBuild,
    dir: *const CGranuleDesc,
    ng: u32,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, b.cast())
        .p(1, dir.cast_mut().cast())
        .u(0, u64::from(ng))
        .i(2, 3);
    let st = unsafe { gran_op(88, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[2].cast() };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_kll_build_sec_try(
    cx: *mut c_void,
    rows: *const c_void,
    seed: u64,
    aux: *mut CAuxBudget,
    secs: *mut CSecInput,
    nsec: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, cx)
        .p(1, rows.cast_mut())
        .p(2, aux.cast())
        .p(3, secs.cast())
        .p(4, nsec.cast())
        .u(0, seed);
    unsafe { gran_op(89, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_uniq_filter_sec_try(
    rel: *mut c_void,
    rows: *const c_void,
    cx: *mut c_void,
    secs: *mut CSecInput,
    nsec: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rh = unsafe { &*rows.cast::<crate::am_table_ffi::table_row_pack::SiftRowsHeadC>() };
    let mut uf = core::ptr::null_mut();
    let st = unsafe {
        crate::f2d_storage_ffi::l0_gc_retire_ffi::sift_rs_uniq_filter_begin(
            rel,
            rh.nrows as u64,
            cx.cast(),
            &mut uf,
            err,
        )
    };
    if st != SiftStatus::Ok || uf.is_null() {
        return st;
    }
    let st = unsafe {
        crate::f2d_storage_ffi::l0_gc_retire_ffi::sift_rs_uniq_filter_add_cols(
            uf,
            rh.cols.cast(),
            rh.ncols,
            rh.nrows as u32,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut uf_len = 0u64;
    let uf_sec = unsafe {
        crate::f2d_storage_ffi::l0_gc_retire_ffi::sift_uniq_filter_finish(uf, &mut uf_len)
    };
    if !uf_sec.is_null() && uf_len > 0 {
        unsafe {
            crate::r3_f2_gp_ffi::granule_part_ffi::write::schema::sift_part_add_section(
                secs, nsec, 0x0217, 0, uf_sec, uf_len, false,
            );
        }
    }
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_r3_gpw_encode_schema_init_try(
    sb: *mut CStringInfoData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_strinfo_init(sb.cast(), err) }
}
