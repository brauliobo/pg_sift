//! Scope journal & journal-make Rust host dispatchers (`sift_cpg_sj_op`, `sift_cpg_sm_op`).

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use std::format;

use crate::{
    am::host_a::NO_LOCK, am::host_a::cm_op, am::host_a::cm_rel_info,
    am::host_a::sift_cpg_get_attnum, am::host_a::sift_cpg_index_close,
    am::host_a::sift_cpg_rel_oid, am::host_a::sift_r3_proj_quote_ident,
};
use crate::{pg_prim::CpgCall, pg_prim::sift_cpg_get_attname};
use crate::{scope::host_a::read_spec, scope::host_a::sc_op};

pub use crate::{scope::host_b2::sift_cpg_sj_op, scope::host_b2::sift_cpg_sm_op};

pub(super) use crate::abi::consts::SIFT_SEG_SCOPE;
pub(super) use crate::scope::host_a::NOTICE_ELEVEL;
pub(super) use crate::{track::hear::ACCESS_EXCLUSIVE_LOCK, track::hear::SHARE_ROW_EXCLUSIVE_LOCK};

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
        crate::am::host_a::sift_r3_proj_source_qualname(sift_cpg_rel_oid(rel), &mut qtbl, eb)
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
    if !unsafe { crate::am::tramps::sift_col_track_ctid(index) } {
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
    let mut rc = CpgCall::default();
    rc.i[0] = 15;
    rc.u[0] = owner as u64;
    rc.i[1] = NO_LOCK as i64;
    let st = unsafe { cm_op(12, &mut rc, eb) };
    if st != SiftStatus::Ok || rc.p[1].is_null() {
        return Ok(0);
    }
    let idx = rc.p[1];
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
