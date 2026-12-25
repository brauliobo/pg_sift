//! Rust SQL test harnesses for Format 1 engine ().

use core::ffi::{c_int, c_void};
#[cfg(feature = "testing")]
use core::ptr;

#[cfg(feature = "testing")]
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
#[cfg(feature = "testing")]
use sift_host::SiftError;

#[cfg(feature = "testing")]
use crate::guard::host_try;
#[cfg(feature = "testing")]
use crate::r3_col_ffi::pg_prim::{
    sift_cpg_arg_bool, sift_cpg_arg_i32, sift_cpg_arg_i64, sift_cpg_arg_isnull, sift_cpg_arg_oid,
    sift_cpg_srf_init, sift_cpg_tuple_form_datum,
};
#[cfg(feature = "testing")]
use crate::r3_f1_bm_ffi::f1_engine::misc_orch::sift_rs_eng_group_tids_by_block;

/// Flat info for `sift_test_f1_ops` returned by PG store ops inspection.
#[repr(C)]
#[derive(Debug, Default)]
pub struct TestF1OpsInfoC {
    pub has_ops: bool,
    pub sorted_by: bool,
    pub has_unnest: bool,
    pub has_cube: bool,
    pub lead_att: c_int,
    pub key_leaf: c_int,
    pub cube_dim: c_int,
    pub cube_meas: c_int,
}

#[cfg(feature = "testing")]
unsafe extern "C" {
    #[cfg(feature = "testing")]
    fn sift_cpg_test_f1_ops_info(
        relid: u32,
        is_table: bool,
        att: c_int,
        out: *mut TestF1OpsInfoC,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[cfg(feature = "testing")]
    fn sift_cpg_test_f1_topn_exec(
        fcinfo: *mut c_void,
        relid: u32,
        is_table: bool,
        att: c_int,
        desc: bool,
        nulls_first: bool,
        k: c_int,
        has_gt: bool,
        gt_val: i64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[cfg(feature = "testing")]
    fn sift_cpg_test_f1_unnest_exec(
        fcinfo: *mut c_void,
        relid: u32,
        is_table: bool,
        att: c_int,
        group_att: c_int,
        left: bool,
        recordset: bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[cfg(feature = "testing")]
    fn sift_cpg_test_f1_match_extract_tids(
        fcinfo: *mut c_void,
        relid: u32,
        is_table: bool,
        blks_out: *mut *mut u32,
        offs_out: *mut *mut u16,
        nt_out: *mut c_int,
        filter_out: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[cfg(feature = "testing")]
    fn sift_cpg_test_f1_filter_add_page(
        f: *mut c_void,
        blk: u32,
        offmask: *const u64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[cfg(feature = "testing")]
    fn sift_cpg_test_f1_match_scan(
        rsi: *mut c_void,
        relid: u32,
        is_table: bool,
        att: c_int,
        filter: *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/* ---- SIFT_TESTING SQL harnesses (sift_test_f1_{ops,topn,unnest,match}) ---- */

#[cfg(feature = "testing")]
struct AddPageCtx {
    f: *mut c_void,
    err: Option<SiftError>,
}

#[cfg(feature = "testing")]
unsafe extern "C" fn add_page_cb(cp: *mut c_void, blk: u32, offmask: *const u64) {
    let ctx = unsafe { &mut *cp.cast::<AddPageCtx>() };
    if ctx.err.is_some() {
        return;
    }
    if let Err(e) =
        host_try(|heb| unsafe { sift_cpg_test_f1_filter_add_page(ctx.f, blk, offmask, heb) })
    {
        ctx.err = Some(e);
    }
}

/// Rust dispatcher for `sift_test_f1_{ops,topn,unnest,match}`.
///
/// # Safety
/// `fcinfo`, `out_d`, and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_ext_test_sql(
    which: c_int,
    fcinfo: *mut c_void,
    out_d: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        unsafe { *out_d = 0 };
        #[cfg(feature = "testing")]
        {
            let relid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
            let is_table = unsafe { sift_cpg_arg_bool(fcinfo, 1) };
            let att = unsafe { sift_cpg_arg_i32(fcinfo, 2) };
            match which {
                0 => {
                    let mut info = TestF1OpsInfoC::default();
                    host_try(|heb| unsafe {
                        sift_cpg_test_f1_ops_info(relid, is_table, att, &mut info, heb)
                    })?;
                    let vals: [usize; 7] = [
                        usize::from(info.has_ops),
                        usize::from(info.sorted_by),
                        info.lead_att as isize as usize,
                        info.key_leaf as isize as usize,
                        usize::from(info.has_unnest),
                        if info.has_cube {
                            info.cube_dim as isize as usize
                        } else {
                            (-1isize) as usize
                        },
                        if info.has_cube {
                            info.cube_meas as isize as usize
                        } else {
                            (-1isize) as usize
                        },
                    ];
                    let nulls = [false; 7];
                    host_try(|heb| unsafe {
                        sift_cpg_tuple_form_datum(fcinfo, vals.as_ptr(), nulls.as_ptr(), out_d, heb)
                    })?;
                }
                1 => {
                    let desc = unsafe { sift_cpg_arg_bool(fcinfo, 3) };
                    let nf = unsafe { sift_cpg_arg_bool(fcinfo, 4) };
                    let k = unsafe { sift_cpg_arg_i32(fcinfo, 5) };
                    let has_gt = !unsafe { sift_cpg_arg_isnull(fcinfo, 6) };
                    let gt = if has_gt {
                        unsafe { sift_cpg_arg_i64(fcinfo, 6) }
                    } else {
                        0
                    };
                    host_try(|heb| unsafe {
                        sift_cpg_test_f1_topn_exec(
                            fcinfo, relid, is_table, att, desc, nf, k, has_gt, gt, heb,
                        )
                    })?;
                }
                2 => {
                    let group_att = unsafe { sift_cpg_arg_i32(fcinfo, 3) };
                    let left = unsafe { sift_cpg_arg_bool(fcinfo, 4) };
                    let recordset = unsafe { sift_cpg_arg_bool(fcinfo, 5) };
                    host_try(|heb| unsafe {
                        sift_cpg_test_f1_unnest_exec(
                            fcinfo, relid, is_table, att, group_att, left, recordset, heb,
                        )
                    })?;
                }
                _ => {
                    let mut rsi: *mut c_void = ptr::null_mut();
                    host_try(|heb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, heb) })?;
                    let mut blks: *mut u32 = ptr::null_mut();
                    let mut offs: *mut u16 = ptr::null_mut();
                    let mut nt = 0i32;
                    let mut filter: *mut c_void = ptr::null_mut();
                    host_try(|heb| unsafe {
                        sift_cpg_test_f1_match_extract_tids(
                            fcinfo,
                            relid,
                            is_table,
                            &mut blks,
                            &mut offs,
                            &mut nt,
                            &mut filter,
                            heb,
                        )
                    })?;
                    let n = nt.max(0) as usize;
                    let mut pairs: Vec<(u32, u16)> = (0..n)
                        .map(|i| unsafe { (*blks.add(i), *offs.add(i)) })
                        .collect();
                    pairs.sort_unstable();
                    let s_blks: Vec<u32> = pairs.iter().map(|p| p.0).collect();
                    let s_offs: Vec<u16> = pairs.iter().map(|p| p.1).collect();
                    let mut actx = AddPageCtx {
                        f: filter,
                        err: None,
                    };
                    unsafe {
                        sift_rs_eng_group_tids_by_block(
                            s_blks.as_ptr(),
                            s_offs.as_ptr(),
                            nt,
                            SIFT_OFFMASK_WORDS,
                            add_page_cb,
                            (&mut actx as *mut AddPageCtx).cast(),
                        );
                    }
                    if let Some(e) = actx.err {
                        return Err(e);
                    }
                    host_try(|heb| unsafe {
                        sift_cpg_test_f1_match_scan(rsi, relid, is_table, att, filter, heb)
                    })?;
                }
            }
        }
        #[cfg(not(feature = "testing"))]
        let _ = (which, fcinfo);
        Ok(())
    })
}
