//! SQL API entrypoints (`index_format`, `parts`, `space`, `maintain`, `status`, `derived_lag`).

use super::pg;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::csys::sql_api::{
    CMaintainResult, sift_rs_index_format, sift_rs_maintain_exec, sift_rs_maintain_status_name,
    sift_rs_parts_exec, sift_rs_space_exec,
};
use crate::csys::sql_status::{
    ST_NCOLS, sift_rs_derived_lag, sift_rs_l0_backlog_due, sift_rs_status_run,
    sift_rs_table_options_unapplied,
};

// =========================================================================
// 1. SQL Host Adapters & Direct C-ABI Entrypoints (`sql_host.c` -> Rust)
// =========================================================================

use crate::crt::host::sql::MAINTAIN_TYPES;
use crate::crt::host::sql::PART_TYPES;
use crate::crt::host::sql::SPACE_TYPES;
use crate::crt::host::sql::STATUS_TYPES;
use crate::crt::host::sql::check_desc_inner;
use crate::crt::host::sql::sift_sql_host_prevent_ro_or_recovery;
use crate::crt::host::sql::sift_sql_host_text_datum;

pub(crate) unsafe fn sift_crt_index_format(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    out_datum: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut v = [0usize; 4];
    let mut nulls = [false; 4];
    st_try!(unsafe { sift_rs_index_format(relid, v.as_mut_ptr(), nulls.as_mut_ptr(), err) });
    let mut d = 0u64;
    st_try!(unsafe {
        super::return_value(&mut d, |result| {
            pg::sift_crt_pg_result_row(
                fcinfo.cast(),
                v.as_mut_ptr().cast(),
                nulls.as_mut_ptr().cast(),
                result,
                err,
            )
        })
    });
    unsafe { *out_datum = d as usize };
    SiftStatus::Ok
}

#[repr(C)]
struct CPartResult {
    rsi: *mut c_void,
    v: [usize; 14],
    nulls: [bool; 14],
}

pub(crate) unsafe fn sift_crt_parts(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rsi = ptr::null_mut();
    st_try!(unsafe {
        super::return_value(&mut rsi, |result| {
            pg::sift_crt_pg_init_srf(fcinfo.cast(), result, err)
        })
    });
    let desc = unsafe { pg::sift_crt_pg_set_desc(rsi) as usize as *mut c_void };
    st_try!(unsafe { check_desc_inner(desc, &PART_TYPES, 14, 14, err) });
    let mut row = CPartResult {
        rsi,
        v: [0; 14],
        nulls: [false; 14],
    };
    unsafe { sift_rs_parts_exec(relid, (&raw mut row).cast(), err) }
}

pub(crate) unsafe fn sift_crt_space(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rsi = ptr::null_mut();
    st_try!(unsafe {
        super::return_value(&mut rsi, |result| {
            pg::sift_crt_pg_init_srf(fcinfo.cast(), result, err)
        })
    });
    let desc = unsafe { pg::sift_crt_pg_set_desc(rsi) as usize as *mut c_void };
    st_try!(unsafe { check_desc_inner(desc, &SPACE_TYPES, 17, 18, err) });
    let mut v = [0usize; 18];
    let mut nulls = [false; 18];
    st_try!(unsafe { sift_rs_space_exec(relid, v.as_mut_ptr(), nulls.as_mut_ptr(), err) });
    unsafe {
        pg::sift_crt_pg_put_values(
            rsi,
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
    st_try!(unsafe { sift_sql_host_prevent_ro_or_recovery(c"sift.maintain()".as_ptr(), err) });
    let mut rsi = ptr::null_mut();
    st_try!(unsafe {
        super::return_value(&mut rsi, |result| {
            pg::sift_crt_pg_init_srf(fcinfo.cast(), result, err)
        })
    });
    let desc = unsafe { pg::sift_crt_pg_set_desc(rsi) as usize as *mut c_void };
    st_try!(unsafe { check_desc_inner(desc, &MAINTAIN_TYPES, 6, 7, err) });
    let mut res = CMaintainResult {
        busy: false,
        dead_rows: 0,
        promoted: 0,
        merged: 0,
        blocks_before: 0,
        blocks_after: 0,
        step: 0,
        shrink_blocked: 0,
    };
    st_try!(unsafe { sift_rs_maintain_exec(relid, &mut res, err) });
    let mut v = [0usize; 7];
    let nulls = [false; 7];
    v[0] = usize::from(res.busy);
    v[1] = res.dead_rows as usize;
    v[2] = res.promoted as u32 as usize;
    v[3] = res.merged as u32 as usize;
    v[4] = res.blocks_before as usize;
    v[5] = res.blocks_after as usize;
    if unsafe { pg::sift_crt_pg_attr_types(desc, ptr::null()) } > 6 {
        let name = sift_rs_maintain_status_name(res.step, res.busy);
        st_try!(unsafe { sift_sql_host_text_datum(name, &mut v[6], err) });
    }
    unsafe {
        pg::sift_crt_pg_put_values(
            rsi,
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
            pg::sift_crt_pg_init_srf(fcinfo.cast(), result, err)
        })
    });
    let desc = unsafe { pg::sift_crt_pg_set_desc(rsi) as usize as *mut c_void };
    let expected = if with_health {
        (ST_NCOLS + 1) as c_int
    } else {
        ST_NCOLS as c_int
    };
    let nmin = if with_health { expected } else { 44 };
    st_try!(unsafe { check_desc_inner(desc, &STATUS_TYPES, nmin, expected, err) });
    unsafe { sift_rs_status_run(has_relid, relid, with_health, rsi, err) }
}

pub(crate) unsafe fn sift_crt_derived_lag(
    relid: u32,
    out_datum: *mut usize,
    out_isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_derived_lag(relid, out_datum, out_isnull, err) }
}

pub(crate) unsafe fn sift_crt_table_options_unapplied(
    relid: u32,
    out_res: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_table_options_unapplied(relid, out_res, err) }
}

pub(crate) unsafe fn sift_crt_l0_backlog_due(
    relid: u32,
    out_res: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_l0_backlog_due(relid, out_res, err) }
}
