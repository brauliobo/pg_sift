//! SQL API entrypoints (`index_format`, `parts`, `space`, `maintain`, `status`, `derived_lag`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{
    ERRCODE_OBJECT_NOT_IN_PREREQ, ERRCODE_WRONG_OBJECT_TYPE, OP_DATUM_CSTR_TEXT,
    OP_DATUM_NUMERIC_IN, OP_DATUM_RESULT_ROW, OP_INSPECT_PREVENT_RO, OP_MCXT_CREATE_ALLOCSET,
    OP_REL_NBLOCKS, OP_SQL_ACTIVE_IDXS, OP_SQL_API_OPEN, OP_SQL_COLLECT_CANDS, OP_SQL_DER_BASE_OID,
    OP_SQL_DER_MAINT, OP_SQL_DER_STATUS, OP_SQL_DESC_EXTRACT, OP_SQL_FG_PACE_ENTER,
    OP_SQL_FG_PACE_PAY, OP_SQL_INSPECT_LW, OP_SQL_INSPECT_MAINT, OP_SQL_INSPECT_SPACE,
    OP_SQL_INSPECT_STATUS, OP_SQL_L0_BACKLOG_DUE, OP_SQL_LOCK_BUSY, OP_SQL_MAINT_F2_PROBE,
    OP_SQL_MAINT_TBL_ACL, OP_SQL_PARTS_RUN, OP_SQL_RELID_IS_DER, OP_SQL_STATUS_EMIT,
    OP_SQL_STATUS_GUARDED, OP_SQL_STATUS_PEEK_OPS, OP_SQL_TBL_OPTS_UNAPP, OP_SRF_INIT,
    OP_TUPLESTORE_PUT, Q_MCXT_DELETE, Q_MCXT_RESET, Q_SQL_API_CLOSE, Q_SQL_FG_PACE_LEAVE,
    Q_SQL_GET_AM_NAME, Q_SQL_NOTE_MAINT_OBS, Q_SQL_NOW_AND_WAL, Q_SQL_REL_AM,
    Q_SQL_REL_CLOSE_SHARE, crt_call, crt_q, crt_ret_bool, crt_ret_ptr, crt_ret_u32, crt_ret_u64,
    crt_void, set_invariant, set_pg_err, sift_par_host_pfree, sift_r3_host_check_interrupts,
    sift_r3_host_recovery_in_progress, sift_r3_host_rel_name,
};
use crate::r3_core_ffi::meta_peek::{sift_rs_r3_meta_resolve_major, sift_rs_r3_meta_resolve_minor};
use crate::r3_core_ffi::misc::sift_shrink_block_name;
use crate::r3_core_ffi::{cstr_or_empty, pg_rs_call, st_try};
use crate::r3_csys_ffi::sql_api::{
    CApiRel, CApiSpace, CMaintainResult, sift_rs_api_check_desc, sift_rs_api_percent_str,
    sift_rs_api_ratio_str, sift_rs_index_format, sift_rs_maintain_exec, sift_rs_maintain_f2,
    sift_rs_maintain_status_name, sift_rs_parts_exec, sift_rs_space_exec,
};
use crate::r3_csys_ffi::sql_status::{
    CStatusCandidate, CStatusRow, ST_NCOLS, sift_rs_derived_lag, sift_rs_l0_backlog_due,
    sift_rs_status_one, sift_rs_status_row_unreadable, sift_rs_status_run,
    sift_rs_table_options_unapplied,
};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

// =========================================================================
// 1. SQL Host Adapters & Direct C-ABI Entrypoints (`sql_host.c` -> Rust)
// =========================================================================

use super::sql_host::{
    MAINTAIN_TYPES, PART_TYPES, SPACE_TYPES, STATUS_TYPES, check_desc_inner,
    sift_sql_host_prevent_ro_or_recovery, sift_sql_host_text_datum,
};

pub(crate) unsafe extern "C" fn sift_crt_index_format(
    fcinfo: *mut c_void,
    relid: u32,
    out_datum: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut v = [0usize; 4];
    let mut nulls = [false; 4];
    st_try!(unsafe { sift_rs_index_format(relid, v.as_mut_ptr(), nulls.as_mut_ptr(), err) });
    let mut d = 0u64;
    st_try!(unsafe {
        crt_ret_u64(
            OP_DATUM_RESULT_ROW,
            &[fcinfo, v.as_mut_ptr().cast(), nulls.as_mut_ptr().cast()],
            &[],
            &[],
            &mut d,
            err,
        )
    });
    unsafe { *out_datum = d as usize };
    SiftStatus::Ok
}

#[repr(C)]
struct CPartRow {
    rsi: *mut c_void,
    v: [usize; 14],
    nulls: [bool; 14],
}

pub(crate) unsafe extern "C" fn sift_crt_parts(
    fcinfo: *mut c_void,
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rsi: *mut c_void = ptr::null_mut();
    st_try!(unsafe { crt_ret_ptr(OP_SRF_INIT, &[fcinfo], &[], &[], &mut rsi, err) });
    let mut desc: *mut c_void = ptr::null_mut();
    st_try!(unsafe { crt_ret_ptr(OP_SQL_DESC_EXTRACT, &[rsi], &[], &[1], &mut desc, err) });
    st_try!(unsafe { check_desc_inner(desc, &PART_TYPES, 14, 14, err) });
    let mut row = CPartRow {
        rsi,
        v: [0; 14],
        nulls: [false; 14],
    };
    unsafe { sift_rs_parts_exec(relid, (&raw mut row).cast(), err) }
}

pub(crate) unsafe extern "C" fn sift_crt_space(
    fcinfo: *mut c_void,
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rsi: *mut c_void = ptr::null_mut();
    st_try!(unsafe { crt_ret_ptr(OP_SRF_INIT, &[fcinfo], &[], &[], &mut rsi, err) });
    let mut desc: *mut c_void = ptr::null_mut();
    st_try!(unsafe { crt_ret_ptr(OP_SQL_DESC_EXTRACT, &[rsi], &[], &[1], &mut desc, err) });
    st_try!(unsafe { check_desc_inner(desc, &SPACE_TYPES, 17, 18, err) });
    let mut v = [0usize; 18];
    let mut nulls = [false; 18];
    st_try!(unsafe { sift_rs_space_exec(relid, v.as_mut_ptr(), nulls.as_mut_ptr(), err) });
    unsafe {
        crt_void(
            OP_TUPLESTORE_PUT,
            &[
                rsi,
                v.as_ptr().cast_mut().cast(),
                nulls.as_ptr().cast_mut().cast(),
            ],
            &[],
            &[],
            err,
        )
    }
}

pub(crate) unsafe extern "C" fn sift_crt_maintain(
    fcinfo: *mut c_void,
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    st_try!(unsafe { sift_sql_host_prevent_ro_or_recovery(c"sift.maintain()".as_ptr(), err) });
    let mut rsi: *mut c_void = ptr::null_mut();
    st_try!(unsafe { crt_ret_ptr(OP_SRF_INIT, &[fcinfo], &[], &[], &mut rsi, err) });
    let mut desc: *mut c_void = ptr::null_mut();
    st_try!(unsafe { crt_ret_ptr(OP_SQL_DESC_EXTRACT, &[rsi], &[], &[1], &mut desc, err) });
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
    let mut natts = 0i32;
    if let Ok(a) = unsafe {
        crt_call(
            OP_SQL_DESC_EXTRACT,
            &[desc, ptr::null_mut()],
            &[0],
            &[],
            err,
        )
    } {
        natts = a.i[0] as i32;
    }
    if natts > 6 {
        let name = sift_rs_maintain_status_name(res.step, res.busy);
        st_try!(unsafe { sift_sql_host_text_datum(name, &mut v[6], err) });
    }
    unsafe {
        crt_void(
            OP_TUPLESTORE_PUT,
            &[
                rsi,
                v.as_ptr().cast_mut().cast(),
                nulls.as_ptr().cast_mut().cast(),
            ],
            &[],
            &[],
            err,
        )
    }
}

pub(crate) unsafe extern "C" fn sift_crt_status(
    fcinfo: *mut c_void,
    has_relid: bool,
    relid: u32,
    with_health: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rsi: *mut c_void = ptr::null_mut();
    st_try!(unsafe { crt_ret_ptr(OP_SRF_INIT, &[fcinfo], &[], &[], &mut rsi, err) });
    let mut desc: *mut c_void = ptr::null_mut();
    st_try!(unsafe { crt_ret_ptr(OP_SQL_DESC_EXTRACT, &[rsi], &[], &[1], &mut desc, err) });
    let expected = if with_health {
        (ST_NCOLS + 1) as c_int
    } else {
        ST_NCOLS as c_int
    };
    let nmin = if with_health { expected } else { 44 };
    st_try!(unsafe { check_desc_inner(desc, &STATUS_TYPES, nmin, expected, err) });
    unsafe { sift_rs_status_run(has_relid, relid, with_health, rsi, err) }
}

pub(crate) unsafe extern "C" fn sift_crt_derived_lag(
    relid: u32,
    out_datum: *mut usize,
    out_isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_derived_lag(relid, out_datum, out_isnull, err) }
}

pub(crate) unsafe extern "C" fn sift_crt_table_options_unapplied(
    relid: u32,
    out_res: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_table_options_unapplied(relid, out_res, err) }
}

pub(crate) unsafe extern "C" fn sift_crt_l0_backlog_due(
    relid: u32,
    out_res: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_l0_backlog_due(relid, out_res, err) }
}
