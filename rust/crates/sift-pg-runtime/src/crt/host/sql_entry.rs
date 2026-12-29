use super::pg;
use crate::crt::host::sql::{
    MAINTAIN_TYPES, PART_TYPES, SPACE_TYPES, STATUS_TYPES, check_desc_inner,
    sift_sql_host_prevent_ro_or_recovery, sift_sql_host_text_datum,
};
use crate::csys::sql_api::{
    sift_rs_index_format, sift_rs_maintain_exec, sift_rs_maintain_status_name, sift_rs_parts_exec,
    sift_rs_space_exec,
};
use crate::csys::sql_status::{ST_NCOLS, sift_rs_status_run};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
pub(crate) unsafe fn sift_crt_index_format(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    err: &mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    unsafe {
        let mut v = [0usize; 4];
        let mut nulls = [false; 4];
        sift_rs_index_format(relid, &mut v, &mut nulls, err)?;
        let mut d = 0u64;
        super::return_value(&mut d, |result| {
            pg::sift_crt_pg_result_row(
                fcinfo.cast(),
                v.as_mut_ptr().cast(),
                nulls.as_mut_ptr().cast(),
                result,
                err,
            )
        })
        .into_result()?;
        Ok(d as usize)
    }
}
#[repr(C)]
struct CPartResult {
    rsi: *mut sift_abi::handles::ReturnSetInfo,
    v: [usize; 14],
    nulls: [bool; 14],
}
unsafe fn init_srf_desc(
    fcinfo: *mut sift_abi::HostCallInfo,
    types: &[u32],
    min_cols: i32,
    max_cols: i32,
    err: &mut SiftErrBuf,
) -> Result<(*mut sift_abi::handles::ReturnSetInfo, *mut u8), SiftStatus> {
    let mut rsi = ptr::null_mut();
    unsafe {
        super::return_value(&mut rsi, |r| {
            pg::sift_crt_pg_init_srf(fcinfo.cast(), r, err)
        })
    }
    .into_result()?;
    let desc = unsafe { pg::sift_crt_pg_set_desc(rsi) as usize as *mut u8 };
    unsafe { check_desc_inner(desc.cast(), types, min_cols, max_cols, err)? };
    Ok((rsi.cast(), desc.cast()))
}
pub(crate) unsafe fn sift_crt_parts(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let (rsi, _) = unsafe { init_srf_desc(fcinfo, &PART_TYPES, 14, 14, err)? };
    let mut row = CPartResult {
        rsi: rsi.cast(),
        v: [0; 14],
        nulls: [false; 14],
    };
    unsafe { sift_rs_parts_exec(relid, (&raw mut row).cast(), err) }
}
pub(crate) unsafe fn sift_crt_space(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let (rsi, _) = unsafe { init_srf_desc(fcinfo, &SPACE_TYPES, 17, 18, err)? };
    let mut v = [0usize; 18];
    let mut nulls = [false; 18];
    unsafe { sift_rs_space_exec(relid, &mut v, &mut nulls, err)? };
    unsafe {
        pg::sift_crt_pg_put_values(
            rsi.cast(),
            v.as_ptr().cast_mut().cast(),
            nulls.as_ptr().cast_mut().cast(),
            err,
        )
    }
    .into_result()
}
pub(crate) unsafe fn sift_crt_maintain(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe { sift_sql_host_prevent_ro_or_recovery(c"sift.maintain()".as_ptr(), err)? };
    let (rsi, desc) = unsafe { init_srf_desc(fcinfo, &MAINTAIN_TYPES, 6, 7, err)? };
    let res = unsafe { sift_rs_maintain_exec(relid, err)? };
    let mut v = [0usize; 7];
    let nulls = [false; 7];
    v[0] = usize::from(res.busy);
    v[1] = res.dead_rows as usize;
    v[2] = res.promoted as u32 as usize;
    v[3] = res.merged as u32 as usize;
    v[4] = res.blocks_before as usize;
    v[5] = res.blocks_after as usize;
    if unsafe { pg::sift_crt_pg_attr_types(desc.cast(), ptr::null()) } > 6 {
        let name = sift_rs_maintain_status_name(res.step, res.busy);
        v[6] = unsafe { sift_sql_host_text_datum(name, err)? };
    }
    unsafe {
        pg::sift_crt_pg_put_values(
            rsi.cast(),
            v.as_ptr().cast_mut().cast(),
            nulls.as_ptr().cast_mut().cast(),
            err,
        )
    }
    .into_result()
}
pub(crate) unsafe fn sift_crt_status(
    fcinfo: *mut sift_abi::HostCallInfo,
    has_relid: bool,
    relid: u32,
    with_health: bool,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let expected = if with_health {
        (ST_NCOLS + 1) as i32
    } else {
        ST_NCOLS as i32
    };
    let nmin = if with_health { expected } else { 44 };
    let (rsi, _) = unsafe { init_srf_desc(fcinfo, &STATUS_TYPES, nmin, expected, err)? };
    unsafe { sift_rs_status_run(has_relid, relid, with_health, rsi.cast(), err) }
}
