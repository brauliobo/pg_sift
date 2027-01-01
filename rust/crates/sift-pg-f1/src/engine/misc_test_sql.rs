use crate::col::pg_prim::init_srf;
#[cfg(feature = "testing")]
use crate::col::pg_prim::sift_cpg_tuple_form_datum;
use core::ffi::c_int;
#[cfg(feature = "testing")]
use sift_host::SiftError;
use sift_pg_base::pg::CallArgs;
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
use crate::engine::pg::test_sql::{
    sift_cpg_test_f1_match_scan, sift_cpg_test_f1_ops_info, sift_cpg_test_f1_topn_exec, sift_cpg_test_f1_unnest_exec,
};
/* ---- SIFT_TESTING SQL harnesses (sift_test_f1_{ops,topn,unnest,match}) ---- */
pub(crate) unsafe fn sift_rs_f1_ext_test_sql(
    which: c_int,
    fcinfo: &sift_abi::HostCallInfo,
    out_d: &mut usize,
) -> Result<(), SiftError> {
    unsafe {
        *out_d = 0;
        #[cfg(feature = "testing")]
        {
            let (relid, is_table, att) =
                (fcinfo.args().value::<u32>(0), fcinfo.args().value::<bool>(1), fcinfo.args().value::<i32>(2));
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
                        if info.has_cube { info.cube_dim as isize as usize } else { (-1isize) as usize },
                        if info.has_cube { info.cube_meas as isize as usize } else { (-1isize) as usize },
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
                    let (desc, nf, k) =
                        (fcinfo.args().value::<bool>(3), fcinfo.args().value::<bool>(4), fcinfo.args().value::<i32>(5));
                    let has_gt = !fcinfo.args().is_null(6);
                    let gt = if has_gt { fcinfo.args().value::<i64>(6) } else { 0 };
                    sift_cpg_test_f1_topn_exec(fcinfo, relid, is_table, att, desc, nf, k, has_gt, gt)?;
                }
                2 => {
                    let (group_att, left, recordset) =
                        (fcinfo.args().value::<i32>(3), fcinfo.args().value::<bool>(4), fcinfo.args().value::<bool>(5));
                    sift_cpg_test_f1_unnest_exec(fcinfo, relid, is_table, att, group_att, left, recordset)?;
                }
                _ => {
                    let rsi = init_srf(fcinfo)?.as_ptr();
                    sift_cpg_test_f1_match_scan(fcinfo, &mut *rsi, relid, is_table, att)?;
                }
            }
        }
        #[cfg(not(feature = "testing"))]
        let _ = (which, fcinfo);
        Ok(())
    }
}
