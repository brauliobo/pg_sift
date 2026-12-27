//! Rust SQL test harnesses for Format 1 engine ().

use crate::common::host_out;
use core::ffi::{c_int, c_void};
#[cfg(feature = "testing")]
use core::ptr;

#[cfg(feature = "testing")]
use sift_abi::format::SIFT_OFFMASK_WORDS;
#[cfg(feature = "testing")]
use sift_host::SiftError;

#[cfg(feature = "testing")]
use crate::col::pg_prim::{
    sift_cpg_arg_bool, sift_cpg_arg_i32, sift_cpg_arg_i64, sift_cpg_arg_isnull, sift_cpg_arg_oid,
    sift_cpg_srf_init, sift_cpg_tuple_form_datum,
};
#[cfg(feature = "testing")]
use crate::engine::misc_orch::sift_rs_eng_group_tids_by_block;
#[cfg(feature = "testing")]
#[cfg(feature = "testing")]
use sift_pg_base::host_result;

/// Flat info for `sift_test_f1_ops` returned by PG store ops inspection.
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
use crate::engine::pg::test_sql::sift_cpg_test_f1_filter_add_page;
use crate::engine::pg::test_sql::sift_cpg_test_f1_match_extract_tids;
use crate::engine::pg::test_sql::sift_cpg_test_f1_match_scan;
use crate::engine::pg::test_sql::sift_cpg_test_f1_ops_info;
use crate::engine::pg::test_sql::sift_cpg_test_f1_topn_exec;
use crate::engine::pg::test_sql::sift_cpg_test_f1_unnest_exec;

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
    if let Err(e) = unsafe { host_result!(sift_cpg_test_f1_filter_add_page(ctx.f, blk, offmask)) } {
        ctx.err = Some(e);
    }
}

/// Rust dispatcher for `sift_test_f1_{ops,topn,unnest,match}`.
///
/// # Safety
/// `fcinfo`, `out_d` must be valid.
pub(crate) unsafe fn sift_rs_f1_ext_test_sql(
    which: c_int,
    fcinfo: *mut sift_abi::HostCallInfo,
    out_d: *mut usize,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *out_d = 0;
        #[cfg(feature = "testing")]
        {
            let (relid, is_table, att) = (
                sift_cpg_arg_oid(fcinfo, 0),
                sift_cpg_arg_bool(fcinfo, 1),
                sift_cpg_arg_i32(fcinfo, 2),
            );
            match which {
                0 => {
                    let mut info = TestF1OpsInfoC::default();
                    sift_cpg_test_f1_ops_info(relid, is_table, att, &mut info)?;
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

                    sift_pg_base::host_result!(sift_cpg_tuple_form_datum(
                        fcinfo,
                        vals.as_ptr(),
                        nulls.as_ptr(),
                        out_d
                    ))?;
                }
                1 => {
                    let (desc, nf, k) = (
                        sift_cpg_arg_bool(fcinfo, 3),
                        sift_cpg_arg_bool(fcinfo, 4),
                        sift_cpg_arg_i32(fcinfo, 5),
                    );
                    let has_gt = !sift_cpg_arg_isnull(fcinfo, 6);
                    let gt = if has_gt {
                        sift_cpg_arg_i64(fcinfo, 6)
                    } else {
                        0
                    };

                    sift_cpg_test_f1_topn_exec(
                        fcinfo, relid, is_table, att, desc, nf, k, has_gt, gt,
                    )?;
                }
                2 => {
                    let (group_att, left, recordset) = (
                        sift_cpg_arg_i32(fcinfo, 3),
                        sift_cpg_arg_bool(fcinfo, 4),
                        sift_cpg_arg_bool(fcinfo, 5),
                    );

                    sift_cpg_test_f1_unnest_exec(
                        fcinfo, relid, is_table, att, group_att, left, recordset,
                    )?;
                }
                _ => {
                    let rsi: *mut c_void = host_out(ptr::null_mut(), |output, err| {
                        sift_cpg_srf_init(fcinfo, output, err)
                    })?;
                    let mut blks = ptr::null_mut();
                    let mut offs = ptr::null_mut();
                    let mut nt = 0i32;
                    let mut filter = ptr::null_mut();

                    sift_cpg_test_f1_match_extract_tids(
                        fcinfo,
                        relid,
                        is_table,
                        &mut blks,
                        &mut offs,
                        &mut nt,
                        &mut filter,
                    )?;
                    let n = nt.max(0) as usize;
                    let mut pairs: Vec<(u32, u16)> =
                        (0..n).map(|i| (*blks.add(i), *offs.add(i))).collect();
                    pairs.sort_unstable();
                    let s_blks: Vec<u32> = pairs.iter().map(|p| p.0).collect();
                    let s_offs: Vec<u16> = pairs.iter().map(|p| p.1).collect();
                    let mut actx = AddPageCtx {
                        f: filter,
                        err: None,
                    };

                    sift_rs_eng_group_tids_by_block(
                        s_blks.as_ptr(),
                        s_offs.as_ptr(),
                        nt,
                        SIFT_OFFMASK_WORDS,
                        add_page_cb,
                        (&raw mut actx).cast(),
                    );

                    if let Some(e) = actx.err {
                        return Err(e);
                    }
                    sift_cpg_test_f1_match_scan(rsi, relid, is_table, att, filter)?;
                }
            }
        }
        #[cfg(not(feature = "testing"))]
        let _ = (which, fcinfo);
        Ok(())
    }
}
