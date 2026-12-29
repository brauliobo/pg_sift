use super::pg;
use crate::crt::host::sql::{
    MAINTAIN_TYPES, PART_TYPES, SPACE_TYPES, STATUS_TYPES, check_desc_inner,
    sift_sql_host_prevent_ro_or_recovery, sift_sql_host_text_datum,
};
use crate::csys::sql_api::{
    sift_rs_index_format, sift_rs_maintain_exec, sift_rs_maintain_status_name, sift_rs_parts_exec,
    sift_rs_space_exec,
};
use crate::csys::sql_status::{
    ST_NCOLS, sift_rs_derived_lag, sift_rs_l0_backlog_due, sift_rs_status_run,
    sift_rs_table_options_unapplied,
};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
pub(crate) unsafe fn sift_crt_index_format(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    out_datum: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut v = [0usize; 4];
        let mut nulls = [false; 4];
        if let Err(st) = sift_rs_index_format(relid, &mut v, &mut nulls, &mut *err) {
            return st;
        }
        let mut d = 0u64;
        st_try!(super::return_value(&mut d, |result| {
            pg::sift_crt_pg_result_row(
                fcinfo.cast(),
                v.as_mut_ptr().cast(),
                nulls.as_mut_ptr().cast(),
                result,
                err,
            )
        }));
        *out_datum = d as usize;
        SiftStatus::Ok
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
    err: *mut SiftErrBuf,
) -> Result<(*mut sift_abi::handles::ReturnSetInfo, *mut u8), SiftStatus> {
    let mut rsi = ptr::null_mut();
    let st = unsafe {
        super::return_value(&mut rsi, |r| {
            pg::sift_crt_pg_init_srf(fcinfo.cast(), r, &mut *err)
        })
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let desc = unsafe { pg::sift_crt_pg_set_desc(rsi) as usize as *mut u8 };
    let st2 = unsafe { check_desc_inner(desc.cast(), types, min_cols, max_cols, &mut *err) };
    if st2 != SiftStatus::Ok {
        return Err(st2);
    }
    Ok((rsi.cast(), desc.cast()))
}
pub(crate) unsafe fn sift_crt_parts(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (rsi, _) = match unsafe { init_srf_desc(fcinfo, &PART_TYPES, 14, 14, &mut *err) } {
        Ok(r) => r,
        Err(st) => return st,
    };
    let mut row = CPartResult {
        rsi: rsi.cast(),
        v: [0; 14],
        nulls: [false; 14],
    };
    super::status_from_result(unsafe {
        sift_rs_parts_exec(relid, (&raw mut row).cast(), &mut *err)
    })
}
pub(crate) unsafe fn sift_crt_space(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (rsi, _) = match unsafe { init_srf_desc(fcinfo, &SPACE_TYPES, 17, 18, &mut *err) } {
        Ok(r) => r,
        Err(st) => return st,
    };
    let mut v = [0usize; 18];
    let mut nulls = [false; 18];
    if let Err(st) = unsafe { sift_rs_space_exec(relid, &mut v, &mut nulls, &mut *err) } {
        return st;
    }
    unsafe {
        pg::sift_crt_pg_put_values(
            rsi.cast(),
            v.as_ptr().cast_mut().cast(),
            nulls.as_ptr().cast_mut().cast(),
            err,
        )
    }
}
pub(crate) unsafe fn sift_crt_maintain(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    st_try!(unsafe {
        sift_sql_host_prevent_ro_or_recovery(c"sift.maintain()".as_ptr(), &mut *err)
    });
    let (rsi, desc) = match unsafe { init_srf_desc(fcinfo, &MAINTAIN_TYPES, 6, 7, &mut *err) } {
        Ok(r) => r,
        Err(st) => return st,
    };
    let res = match unsafe { sift_rs_maintain_exec(relid, &mut *err) } {
        Ok(res) => res,
        Err(st) => return st,
    };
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
        st_try!(unsafe { sift_sql_host_text_datum(name, &mut v[6], &mut *err) });
    }
    unsafe {
        pg::sift_crt_pg_put_values(
            rsi.cast(),
            v.as_ptr().cast_mut().cast(),
            nulls.as_ptr().cast_mut().cast(),
            err,
        )
    }
}
pub(crate) unsafe fn sift_crt_status(
    fcinfo: *mut sift_abi::HostCallInfo,
    has_relid: bool,
    relid: u32,
    with_health: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rsi = ptr::null_mut();
    st_try!(unsafe {
        super::return_value(&mut rsi, |result| {
            pg::sift_crt_pg_init_srf(fcinfo.cast(), result, &mut *err)
        })
    });
    unsafe {
        let desc = pg::sift_crt_pg_set_desc(rsi) as usize as *mut u8;
        let expected = if with_health {
            (ST_NCOLS + 1) as i32
        } else {
            ST_NCOLS as i32
        };
        let nmin = if with_health { expected } else { 44 };
        st_try!(check_desc_inner(
            desc.cast(),
            &STATUS_TYPES,
            nmin,
            expected,
            &mut *err
        ));
        super::status_from_result(sift_rs_status_run(
            has_relid,
            relid,
            with_health,
            rsi.cast(),
            &mut *err,
        ))
    }
}
pub(crate) unsafe fn sift_crt_derived_lag(
    relid: u32,
    out_datum: *mut usize,
    out_isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_datum = 0;
        *out_isnull = true;
        match sift_rs_derived_lag(relid, &mut *err) {
            Ok(Some(d)) => {
                *out_datum = d;
                *out_isnull = false;
                SiftStatus::Ok
            }
            Ok(None) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}
pub(crate) unsafe fn sift_crt_table_options_unapplied(
    relid: u32,
    out_res: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_res = false;
        match sift_rs_table_options_unapplied(relid, &mut *err) {
            Ok(res) => {
                *out_res = res;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) unsafe fn sift_crt_l0_backlog_due(
    relid: u32,
    out_res: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_res = false;
        match sift_rs_l0_backlog_due(relid, &mut *err) {
            Ok(res) => {
                *out_res = res;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
