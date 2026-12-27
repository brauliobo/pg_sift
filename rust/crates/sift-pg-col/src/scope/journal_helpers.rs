//! Scope journal & journal-make Rust host dispatchers (`sift_cpg_sj_op`, `sift_cpg_sm_op`).

use crate::leaves::access;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use std::format;

use crate::am::relation_access::{
    NO_LOCK, cm_rel_info, sift_cpg_get_attnum, sift_cpg_mcxt_create, sift_cpg_mcxt_current,
    sift_cpg_mcxt_switch, sift_cpg_rel_oid, sift_r3_proj_quote_ident,
};
use crate::pg_prim::{CpgCall, sift_cpg_get_attname, sift_host_pg_mcxt_delete};
use crate::scope::declaration::{read_spec, sc_op};

pub use crate::scope::host_b2::{sift_cpg_sj_op, sift_cpg_sm_op};

pub(super) use crate::abi::consts::SIFT_SEG_SCOPE;
pub(super) use crate::scope::declaration::NOTICE_ELEVEL;
pub(super) use crate::track::hear::{ACCESS_EXCLUSIVE_LOCK, SHARE_ROW_EXCLUSIVE_LOCK};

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
        crate::am::relation_access::sift_r3_proj_source_qualname(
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
    if !unsafe { crate::am::tramps::sift_col_track_ctid(index) } {
        return Ok(0);
    }
    let outer = unsafe { sift_cpg_mcxt_current() };
    let mut cx = ptr::null_mut();
    let st = unsafe {
        sift_cpg_mcxt_create(outer, c"sift scope journal tag".as_ptr(), true, &mut cx, eb)
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    unsafe { sift_cpg_mcxt_switch(cx) };
    let att = unsafe { journal_tagatt(owner, heap, index, eb) };
    unsafe { sift_cpg_mcxt_switch(outer) };
    let st = unsafe { sift_host_pg_mcxt_delete(cx.cast(), eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    att
}

unsafe fn journal_tagatt(
    owner: u32,
    heap: *mut c_void,
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<i16, SiftStatus> {
    let mut sc = CpgCall::default();
    sc.u[0] = u64::from(owner);
    sc.p[1] = index;
    let st = unsafe { sc_op(10, &mut sc, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let specs = sc.p[2].cast::<*const c_void>();
    let mut att = 0i16;
    let n = sc.i[1] as usize;
    let fact = sc.u[1] as u32;
    let hoid = unsafe { sift_cpg_rel_oid(heap) };
    let iinfo = unsafe { cm_rel_info(index) };
    let ik0 = unsafe { *(iinfo.keys) };
    for &s_ptr in unsafe { sift_pg_base::guard::opt_slice(specs, n) } {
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
            let mut rc2_res: u64 = 0;
            if unsafe {
                access::sift_cm_relation_oid(
                    fact as u64,
                    sv.schema as *mut c_void,
                    sv.name as *mut c_void,
                    NO_LOCK as i64,
                    true,
                    &mut rc2_res,
                    eb,
                )
            } != SiftStatus::Ok
                || rc2_res as u32 != hoid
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
            let mut ic_res: i64;
            ic_res = want1 as i64;
            if unsafe { access::sift_cm_index_column(index, &mut ic_res, eb) } == SiftStatus::Ok
                && ic_res != 0
            {
                att = want1;
                break;
            }
        }
        if att != 0 {
            break;
        }
    }
    Ok(att)
}
