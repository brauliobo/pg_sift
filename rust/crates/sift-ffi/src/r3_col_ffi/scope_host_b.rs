//! Scope journal & journal-make Rust host dispatchers (`sift_cpg_sj_op`, `sift_cpg_sm_op`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use std::ffi::CString;
use std::format;

use crate::r3_col_ffi::am_host_a::{
    ACCESS_SHARE_LOCK, NO_LOCK, SIFT_FMT_KNOWN, SIFT_FORMAT_MAJOR, SIFT_META_QUARANTINED, cm_op,
    cm_peek_format, cm_rel_info, sift_cpg_get_attnum, sift_cpg_index_close, sift_cpg_index_open,
    sift_cpg_pfree, sift_cpg_rel_name, sift_cpg_rel_oid, sift_cpg_table_close, sift_cpg_table_open,
    sift_r3_lock_conditional_oid_try, sift_r3_lock_rel_name_try, sift_r3_lock_unlock_oid_try,
    sift_r3_proj_quote_ident, sift_r3_raise_err_try,
};
use crate::r3_col_ffi::am_host_b::CSiftColRel;
use crate::r3_col_ffi::am_tramps::{sift_col_is_index, sift_col_options_row_key};
use crate::r3_col_ffi::ks_host::{ks_cat_act, sift_cm_ks_q_pub};
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_ereport_msg, sift_cpg_get_attname,
};
use crate::r3_col_ffi::scope_decl::sift_rs_scope_path_index;
use crate::r3_col_ffi::scope_host_a::{read_spec, sc_op};
use crate::r3_col_ffi::scope_make::sift_rs_scope_hop_journal;
use crate::r3_col_ffi::scope_tramps::sift_scope_fact_oid;
use crate::r3_f1_bm_ffi::conn::{SiftConnTagsC, sift_conn_keys_free, sift_conn_tags_add};
use crate::r3_tbl2_ffi::col_am_lock::sift_rs_col_drain_writers;
use crate::r3_tbl2_ffi::col_am_rel::sift_rs_col_build_rel;

use sift_abi::format::SIFT_SEG_IMMUTABLE;

pub(crate) use super::scope_host_b2::{sift_cpg_sj_op, sift_cpg_sm_op};

pub(super) use super::scope_host_a::NOTICE_ELEVEL;
pub(super) use super::track_hear::{ACCESS_EXCLUSIVE_LOCK, SHARE_ROW_EXCLUSIVE_LOCK};
pub(super) use crate::r3_f1_bm_ffi::abi::SIFT_SEG_SCOPE;

pub(super) unsafe fn sc_memo_op(
    which: i64,
    ring: i64,
    c: &mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sc = CpgCall::default();
    sc.i[0] = which;
    sc.i[1] = ring;
    sc.u[0] = c.u[0];
    let st = unsafe { sc_op(8, &mut sc, eb) };
    if st == SiftStatus::Ok {
        if which == 0 {
            c.u[0] = sc.u[0];
        } else {
            c.b[0] = sc.b[0];
        }
    }
    st
}

pub(super) unsafe fn sc_attnames2(
    relid: u32,
    a1: i16,
    a2: i16,
    eb: *mut SiftErrBuf,
) -> Result<(*mut c_char, *mut c_char), SiftStatus> {
    let (mut m, mut k) = (ptr::null_mut(), ptr::null_mut());
    let st = unsafe { sift_cpg_get_attname(relid, a1, &mut m, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let st = unsafe { sift_cpg_get_attname(relid, a2, &mut k, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok((m, k))
}

pub(super) unsafe fn sc_fwd_8(
    w: i64,
    c: &mut CpgCall,
    eb: *mut SiftErrBuf,
) -> Result<CpgCall, SiftStatus> {
    let mut sc = *c;
    sc.i[0] = w;
    sc.i[1] = c.i[0];
    sc.i[2] = c.i[1];
    let st = unsafe { sc_op(8, &mut sc, eb) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(sc)
    }
}

pub(super) unsafe fn cstr_lossy(p: *const c_char) -> std::borrow::Cow<'static, str> {
    if p.is_null() {
        std::borrow::Cow::Borrowed("")
    } else {
        unsafe { CStr::from_ptr(p) }.to_string_lossy()
    }
}

pub(super) unsafe fn jstmt_str(
    rel: *mut c_void,
    m: *const c_char,
    k: *const c_char,
    conc: bool,
    eb: *mut SiftErrBuf,
) -> Result<std::string::String, SiftStatus> {
    let mut qtbl = ptr::null_mut();
    let st = unsafe {
        crate::r3_col_ffi::am_host_a::sift_r3_proj_source_qualname(
            sift_cpg_rel_oid(rel),
            &mut qtbl,
            eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let (mut qm, mut qk) = (ptr::null(), ptr::null());
    let st = unsafe { sift_r3_proj_quote_ident(m, &mut qm, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let st = unsafe { sift_r3_proj_quote_ident(k, &mut qk, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let cstr = if conc { "CONCURRENTLY " } else { "" };
    Ok(format!(
        "CREATE INDEX {cstr}ON {} USING sift_col ({}, {}) WITH (track_changes = 'ctid')",
        unsafe { cstr_lossy(qtbl) },
        unsafe { cstr_lossy(qm) },
        unsafe { cstr_lossy(qk) }
    ))
}

pub(super) unsafe fn resolve_tagatt_rs(
    owner: u32,
    heap: *mut c_void,
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<i16, SiftStatus> {
    if !unsafe { crate::r3_col_ffi::am_tramps::sift_col_track_ctid(index) } {
        return Ok(0);
    }
    // Delegate the SysCache + scope_parse lookup cleanly via scope_leaf or Rust
    let mut oc = CpgCall::default();
    oc.i[0] = 16;
    oc.u[0] = owner as u64;
    let st = unsafe { cm_op(12, &mut oc, eb) };
    if st != SiftStatus::Ok || !oc.b[0] {
        return Ok(0);
    }
    let mut idx = ptr::null_mut();
    let mut rc = CpgCall::default();
    rc.i[0] = 15;
    rc.u[0] = owner as u64;
    rc.i[1] = NO_LOCK as i64;
    let st = unsafe { cm_op(12, &mut rc, eb) };
    if st != SiftStatus::Ok || rc.p[1].is_null() {
        return Ok(0);
    }
    idx = rc.p[1];
    let info = unsafe { cm_rel_info(idx) };
    let mut att = 0i16;
    if info.b[1] && info.b[2] {
        let mut sc = CpgCall::default();
        sc.p[0] = idx;
        sc.i[0] = -1;
        if unsafe { sc_op(1, &mut sc, eb) } == SiftStatus::Ok {
            let n = sc.i[1];
            let fact = info.u[1] as u32;
            let hoid = unsafe { sift_cpg_rel_oid(heap) };
            let iinfo = unsafe { cm_rel_info(index) };
            let ik0 = unsafe { *(iinfo.p[2].cast::<i16>()) };
            for i in 0..n {
                sc.i[0] = i;
                if unsafe { sc_op(1, &mut sc, eb) } != SiftStatus::Ok {
                    break;
                }
                let s_ptr = sc.p[3];
                let sv0 = match unsafe { read_spec(s_ptr, 0, eb) } {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let nj = if sv0.has_joined { 3 } else { 1 };
                for j in 0..nj {
                    let sv = match unsafe { read_spec(s_ptr, j, eb) } {
                        Ok(v) => v,
                        Err(_) => continue,
                    };
                    if sv.schema.is_null() && fact == 0 {
                        continue;
                    }
                    let mut rc2 = CpgCall::default();
                    rc2.i[0] = 18;
                    rc2.u[0] = fact as u64;
                    rc2.p[0] = sv.schema as *mut c_void;
                    rc2.p[1] = sv.name as *mut c_void;
                    rc2.i[1] = NO_LOCK as i64;
                    rc2.b[0] = true;
                    if unsafe { cm_op(12, &mut rc2, eb) } != SiftStatus::Ok
                        || rc2.u[1] as u32 != hoid
                    {
                        continue;
                    }
                    let a = unsafe { sift_cpg_get_attnum(hoid, sv.a) };
                    let b = unsafe { sift_cpg_get_attnum(hoid, sv.b) };
                    if a <= 0 || b <= 0 {
                        continue;
                    }
                    let (want0, want1) = if j == 2 { (b, a) } else { (a, b) };
                    if ik0 != want0 {
                        continue;
                    }
                    let mut ic = CpgCall::default();
                    ic.i[0] = 4;
                    ic.p[0] = index;
                    ic.i[1] = want1 as i64;
                    if unsafe { cm_op(17, &mut ic, eb) } == SiftStatus::Ok && ic.i[1] != 0 {
                        att = want1;
                        break;
                    }
                }
                if att != 0 {
                    break;
                }
            }
        }
    }
    unsafe { sift_cpg_index_close(idx, NO_LOCK) };
    Ok(att)
}
