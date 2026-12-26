//! Split submodule of `shred_host`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::pg_prim::CpgCall;
use crate::{
    am::host_a::cm_pstrdup, am::host_a::cm_q, am::host_a::cm_rel_info,
    am::host_a::sift_cpg_mcxt_switch, am::host_a::sift_cpg_palloc,
    am::host_a::sift_r3_raise_err_try,
};
use crate::{host::f2_store::sift_rs_shred_spec_parse, host::types::CSiftShredSpec};
use crate::{
    host::sys::sift_rs_col_shred_add_present, host::sys::sift_rs_col_shred_create_for,
    host::sys::sift_rs_col_shred_index_paths, host::sys::sift_rs_col_shred_row_rc,
    host::types::SiftColShredAdapter, host::types::SlotData, host::types::SpecColInfo,
    host::types::SpecGroupInfo,
};
use crate::{pg_rs_call, pg_rs_call_out};
use crate::{shred::abi::CSiftShred, shred::abi::CSiftShredLimits};
use crate::{
    shred::exports::sift_rs_shred_begin, shred::exports::sift_rs_shred_bool,
    shred::exports::sift_rs_shred_create, shred::exports::sift_rs_shred_enter,
    shred::exports::sift_rs_shred_finish, shred::exports::sift_rs_shred_key,
    shred::exports::sift_rs_shred_null, shred::exports::sift_rs_shred_number,
    shred::exports::sift_rs_shred_string, shred::exports::sift_shred_in_row,
    shred::exports::sift_shred_leave, shred::exports::sift_shred_pay,
};
use crate::{
    shred::pg::CR3ArrElem, shred::pg::CR3JsonbVal, shred::pg::sift_rs_shred_array,
    shred::pg::sift_rs_shred_jsonb, shred::pg::sift_rs_shred_value_rc,
};
use crate::{shred::recheck::CSiftShredRecheck, shred::recheck::sift_shred_recheck_begin};

use crate::{
    shred::host::SIFT_COL_PRESENT_NONE, shred::host::SIFT_COL_PRESENT_NULLABLE,
    shred::host::SIFT_SHRED_MAP, shred::host::SIFT_SHRED_NO_KEY,
    shred::host::SIFT_SHRED_RECHECK_BYTES, shred::host::SIFT_SHRED_RECHECK_ELEMS,
    shred::host::SIFT_SHRED_SKIP, shred::host::SIFT_SHRED_STOP, shred::host::sh_op,
    shred::host::sh_q, shred::host::sift_shred_pay_jsonb,
};
use sift_abi::pg::JSONBOID;

pub unsafe fn sift_r3_int8_out(v: i64, out: *mut *mut c_char, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 3).i(1, v);
    let st = unsafe { sh_op(7, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[1].cast() };
    }
    st
}

pub unsafe fn sift_r3_arr_iter_begin(
    arr: *const c_void,
    elem_oid_out: *mut u32,
    it_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 0).p(0, arr as *mut c_void);
    let st = unsafe { sh_op(8, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *elem_oid_out = c.u[0] as u32;
            *it_out = c.p[1];
        }
    }
    st
}

pub unsafe fn sift_r3_arr_iter_next(
    it: *mut c_void,
    elem_oid: u32,
    out: *mut CR3ArrElem,
    has_next_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 1)
        .p(0, it)
        .u(0, elem_oid as u64)
        .p(1, out.cast());
    let st = unsafe { sh_op(8, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *has_next_out = c.b[0] };
    }
    st
}

pub unsafe fn sift_r3_arr_iter_end(it: *mut c_void) {
    let mut c = CpgCall::default();
    c.p[0] = it;
    unsafe { sh_q(7, &mut c) };
}

#[cfg(feature = "testing")]
pub unsafe fn sift_r3_recheck_init_fmgr(
    mcxt: *mut HostMemCtx,
    spec: *const CSiftShredSpec,
    err_cx_out: *mut *mut HostMemCtx,
    in_fns_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 0)
        .p(0, mcxt.cast())
        .p(1, spec as *mut c_void);
    let st = unsafe { sh_op(9, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *err_cx_out = c.p[2].cast();
            *in_fns_out = c.p[3];
        }
    }
    st
}

pub unsafe fn sift_r3_recheck_save_error(
    err_cx: *mut HostMemCtx,
    code_tag: c_int,
    msg: *const c_char,
    edata_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 1)
        .p(0, err_cx.cast())
        .i(1, code_tag as i64)
        .p(1, msg as *mut c_void);
    let st = unsafe { sh_op(9, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *edata_out = c.p[2] };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_recheck_input_call_safe(
    in_fns: *mut c_void,
    col: c_int,
    shred_ty: c_int,
    err_cx: *mut HostMemCtx,
    text: *mut c_char,
    ok_out: *mut bool,
    ival_out: *mut i64,
    fval_out: *mut f64,
    edata_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 2)
        .p(0, in_fns)
        .i(1, col as i64)
        .i(2, shred_ty as i64)
        .p(1, err_cx.cast())
        .p(2, text.cast());
    let st = unsafe { sh_op(9, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *ok_out = c.b[0];
            *ival_out = c.i[3];
            *fval_out = c.d[0];
            *edata_out = c.p[3];
        }
    }
    st
}

pub unsafe fn sift_r3_recheck_value_text(
    v: *const CR3JsonbVal,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 3).p(0, v as *mut c_void);
    let st = unsafe { sh_op(9, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[1].cast() };
    }
    st
}

pub unsafe fn sift_r3_recheck_numeric_int8(num: *const c_void, err_flag: *mut bool) -> i64 {
    let mut c = CpgCall::default();
    c.p[0] = num as *mut c_void;
    unsafe { sh_q(8, &mut c) };
    unsafe { *err_flag = c.b[0] };
    c.i[0]
}

pub unsafe fn sift_r3_recheck_format_type(
    typid: u32,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 4).u(0, typid as u64);
    let st = unsafe { sh_op(9, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[1].cast() };
    }
    st
}

pub unsafe fn sift_r3_recheck_json_null_cast_raises() -> bool {
    let mut c = CpgCall::default();
    unsafe { sh_q(9, &mut c) };
    c.b[0]
}

// ---- flip7_core_root/col_jsonb.rs host wrappers (previously in col_names.c) ----

pub unsafe fn sift_flip7_jsonb_desc_attr_info(
    desc: *const c_void,
    attno: c_int,
    is_jsonb: *mut bool,
    is_array: *mut bool,
) -> *const c_char {
    let mut aq = CpgCall::default()
        .p(0, desc as *mut c_void)
        .i(0, attno as i64);
    unsafe { cm_q(20, &mut aq) };
    let typid = aq.u[0] as u32;
    let mut qc = CpgCall::default();
    qc.u[0] = typid as u64;
    unsafe { sh_q(10, &mut qc) };
    unsafe {
        *is_jsonb = typid == JSONBOID;
        *is_array = qc.b[0];
    }
    aq.p[2].cast()
}

pub unsafe fn sift_flip7_jsonb_spec_parse(
    mcxt: *mut HostMemCtx,
    cleaned: *const c_char,
    ncols_out: *mut c_int,
    ngroups_out: *mut c_int,
) -> *mut c_void {
    let old = unsafe { sift_cpg_mcxt_switch(mcxt.cast()) };
    let mut spec: *mut CSiftShredSpec = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_rs_shred_spec_parse(cleaned, true, &mut spec, &mut eb) };
    unsafe { sift_cpg_mcxt_switch(old) };
    if st != SiftStatus::Ok || spec.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        *ncols_out = (*spec).ncols;
        *ngroups_out = (*spec).ngroups;
    }
    spec.cast()
}

pub unsafe fn sift_flip7_jsonb_spec_col(spec: *const c_void, c: c_int, out: *mut SpecColInfo) {
    let col = unsafe { &*(*spec.cast::<CSiftShredSpec>()).cols.add(c as usize) };
    unsafe {
        *out = SpecColInfo {
            name: col.name,
            shred_type: col.ty,
            group: col.group,
        };
    }
}

pub unsafe fn sift_flip7_jsonb_spec_group(spec: *const c_void, g: c_int, out: *mut SpecGroupInfo) {
    let grp = unsafe { &*(*spec.cast::<CSiftShredSpec>()).groups.add(g as usize) };
    unsafe {
        *out = SpecGroupInfo {
            name: grp.name,
            kind: grp.kind,
            ncols: grp.ncols,
            cols: grp.cols,
        };
    }
}

pub unsafe fn sift_flip7_jsonb_index_desc(
    index: *const c_void,
    natts_out: *mut c_int,
) -> *const c_void {
    let info = unsafe { cm_rel_info(index as *mut c_void) };
    unsafe { *natts_out = info.i[0] as c_int };
    info.p[1]
}

pub unsafe fn sift_flip7_jsonb_present_mask(
    index: *const c_void,
    which: c_int,
    no_present: bool,
) -> u32 {
    if which == SIFT_COL_PRESENT_NONE || (which == SIFT_COL_PRESENT_NULLABLE && no_present) {
        return 0;
    }
    let info = unsafe { cm_rel_info(index as *mut c_void) };
    let natts = (info.i[0] as usize).min(31);
    let indkeys = info.p[2].cast::<i16>();
    let mut mask = 0u32;
    for i in 0..natts {
        let mut aq = CpgCall::default().p(0, info.p[1]).i(0, (i + 1) as i64);
        unsafe { cm_q(20, &mut aq) };
        if aq.u[0] as u32 != 3802 {
            continue;
        }
        let col = unsafe { *indkeys.add(i) };
        let mut nl = true;
        if which == 1 && col != 0 {
            let mut qc = CpgCall::default().u(0, info.u[1]).i(0, i64::from(col));
            unsafe { sh_q(11, &mut qc) };
            nl = qc.b[0];
        }
        if nl {
            mask |= 1u32 << (i + 1);
        }
    }
    mask
}

pub unsafe fn sift_flip7_jsonb_shred_ensure(
    mcxt: *mut HostMemCtx,
    spec: *mut c_void,
    keep_payloads: bool,
) -> *mut c_void {
    let old = unsafe { sift_cpg_mcxt_switch(mcxt.cast()) };
    let mut sh: *mut CSiftShred = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_rs_shred_create(spec.cast(), ptr::null(), true, &mut sh, &mut eb) };
    if st == SiftStatus::Ok && !sh.is_null() {
        let sp = unsafe { &*spec.cast::<CSiftShredSpec>() };
        for g in 1..sp.ngroups as usize {
            if unsafe { (*sp.groups.add(g)).kind } == SIFT_SHRED_MAP {
                let mut hc = CpgCall::default()
                    .p(0, sh.cast())
                    .p(1, unsafe { (*sh).mcxt }.cast());
                let _ = unsafe { sh_op(10, &mut hc, &mut eb) };
                break;
            }
        }
        if keep_payloads {
            unsafe { (*sh).pay_fn = Some(sift_shred_pay_jsonb) };
        }
    } else {
        sh = ptr::null_mut();
    }
    unsafe { sift_cpg_mcxt_switch(old) };
    sh.cast()
}

pub unsafe fn sift_flip7_jsonb_shred_set_pay_fn(sh: *mut c_void) {
    unsafe { (*sh.cast::<CSiftShred>()).pay_fn = Some(sift_shred_pay_jsonb) };
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_flip7_jsonb_shred_row_fill(
    sh_p: *mut c_void,
    mcxt: *mut HostMemCtx,
    natts: c_int,
    names: *const *const c_char,
    has_leaves: *const bool,
    is_array: *const bool,
    values: *const usize,
    isnull: *const bool,
    rc: *mut c_void,
    text_out: *mut *const c_char,
) -> bool {
    let old = unsafe { sift_cpg_mcxt_switch(mcxt.cast()) };
    let sh = unsafe { &mut *sh_p.cast::<CSiftShred>() };
    let saved_limits = sh.limits;
    let saved_pay = sh.pay_fn;
    unsafe { *text_out = ptr::null() };
    if !rc.is_null() {
        sh.limits.max_elems = saved_limits.max_elems.max(SIFT_SHRED_RECHECK_ELEMS);
        sh.limits.max_bytes = saved_limits.max_bytes.max(SIFT_SHRED_RECHECK_BYTES);
        sh.pay_fn = None;
    }
    let mut eb = SiftErrBuf::default();
    let mut ok = true;
    if !rc.is_null() {
        unsafe { sift_shred_recheck_begin(rc.cast::<CSiftShredRecheck>()) };
    }
    if unsafe { sift_rs_shred_begin(sh, &mut eb) } != SiftStatus::Ok {
        ok = false;
    }
    let mut entered = false;
    if ok && unsafe { sift_rs_shred_enter(sh, false, &mut entered, &mut eb) } != SiftStatus::Ok {
        ok = false;
    }
    if ok {
        unsafe { sift_shred_in_row(sh) };
        for i in 0..natts as usize {
            if unsafe { !*has_leaves.add(i) || *isnull.add(i) } {
                continue;
            }
            let nm = unsafe { *names.add(i) };
            let mut k = SIFT_SHRED_SKIP;
            let nmlen = unsafe { core::ffi::CStr::from_ptr(nm) }.to_bytes().len() as c_int;
            if unsafe { sift_rs_shred_key(sh, nm, nmlen, &mut k, &mut eb) } != SiftStatus::Ok {
                ok = false;
                break;
            }
            if k == SIFT_SHRED_SKIP {
                continue;
            }
            sh.ev = ptr::null();
            let mut dc = CpgCall::default()
                .u(0, unsafe { *values.add(i) } as u64)
                .b(0, unsafe { *is_array.add(i) });
            if unsafe { sh_op(11, &mut dc, &mut eb) } != SiftStatus::Ok {
                ok = false;
                break;
            }
            let st = if dc.b[0] {
                unsafe { sift_rs_shred_array(sh, dc.p[0], &mut eb) }
            } else {
                unsafe { sift_rs_shred_value_rc(sh, dc.p[0], rc.cast(), &mut eb) }
            };
            if st != SiftStatus::Ok {
                ok = false;
                break;
            }
            if k == SIFT_SHRED_STOP {
                break;
            }
        }
    }
    if ok {
        unsafe { sift_shred_leave(sh) };
        if unsafe { sift_rs_shred_finish(sh, &mut eb) } != SiftStatus::Ok {
            ok = false;
        }
    }
    if ok && sh.doc.ntext > 0 {
        let mut dst = ptr::null_mut();
        if unsafe { sift_cpg_palloc(mcxt.cast(), sh.doc.ntext as usize, false, &mut dst, &mut eb) }
            == SiftStatus::Ok
        {
            unsafe {
                ptr::copy_nonoverlapping(
                    sh.doc.text.cast::<u8>(),
                    dst.cast::<u8>(),
                    sh.doc.ntext as usize,
                );
                *text_out = dst.cast();
            }
        } else {
            ok = false;
        }
    }
    sh.limits = saved_limits;
    sh.pay_fn = saved_pay;
    unsafe { sift_cpg_mcxt_switch(old) };
    ok
}

pub unsafe fn sift_flip7_jsonb_doc_slot(
    sh: *const c_void,
    col: c_int,
    idx: u32,
    out: *mut SlotData,
) {
    let c = unsafe { &*(*sh.cast::<CSiftShred>()).doc.col.add(col as usize) };
    let i = idx as usize;
    unsafe {
        let val = *c.val.add(i);
        *out = SlotData {
            state: *c.state.add(i),
            tag: *c.tag.add(i),
            val_i: val.i,
            val_f: val.f,
            str_off: val.s.off,
            str_len: val.s.len,
        };
    }
}

pub unsafe fn sift_flip7_jsonb_doc_group_info(
    sh: *const c_void,
    grp: c_int,
    n_out: *mut u32,
    lstate_out: *mut u8,
    ltag_out: *mut u8,
) {
    let g = unsafe { &*(*sh.cast::<CSiftShred>()).doc.grp.add(grp as usize) };
    unsafe {
        *n_out = g.n;
        *lstate_out = *g.lstate;
        *ltag_out = *g.ltag;
    }
}

pub unsafe fn sift_flip7_jsonb_doc_group_key(
    sh_p: *const c_void,
    grp: c_int,
    idx: u32,
    len_out: *mut u32,
) -> *const c_char {
    let sh = unsafe { &*sh_p.cast::<CSiftShred>() };
    let id = unsafe { *(*sh.doc.grp.add(grp as usize)).keyid.add(idx as usize) };
    if id == SIFT_SHRED_NO_KEY {
        ptr::null()
    } else {
        unsafe { crate::host::table::sift_cdict_str(sh.dict.cast(), id, len_out) }
    }
}

pub unsafe fn sift_flip7_jsonb_doc_pay(
    sh_p: *const c_void,
    key: i32,
    slot: u32,
    len_out: *mut u32,
    tag_out: *mut u8,
) -> *const c_char {
    let doc = unsafe { &(*sh_p.cast::<CSiftShred>()).doc };
    unsafe { sift_shred_pay(doc, key, slot, len_out, tag_out) }
}

// ---- Public C-caller trampolines (previously in col_shred_pg.c & col_names.c) ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_create(
    spec: *const CSiftShredSpec,
    limits: *const CSiftShredLimits,
    cached: bool,
) -> *mut CSiftShred {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_shred_create(spec, limits, cached, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_begin(sh: *mut CSiftShred) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_shred_begin(sh, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_key(
    sh: *mut CSiftShred,
    key: *const c_char,
    len: c_int,
) -> c_int {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), SIFT_SHRED_SKIP, |out, eb| {
            sift_rs_shred_key(sh, key, len, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_enter(sh: *mut CSiftShred, is_array: bool) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_shred_enter(sh, is_array, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_null(sh: *mut CSiftShred) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_shred_null(sh, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_bool(sh: *mut CSiftShred, b: bool) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_shred_bool(sh, b, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_string(sh: *mut CSiftShred, s: *const c_char, len: c_int) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_shred_string(sh, s, len, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_number(sh: *mut CSiftShred, text: *const c_char, len: c_int) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_shred_number(sh, text, len, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_finish(sh: *mut CSiftShred) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_shred_finish(sh, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_value_rc(
    sh: *mut CSiftShred,
    jb: *const c_void,
    rc: *mut CSiftShredRecheck,
) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_shred_value_rc(sh, jb, rc, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_jsonb(sh: *mut CSiftShred, jb: *const c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_shred_jsonb(sh, jb, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_array(sh: *mut CSiftShred, arr: *const c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_shred_array(sh, arr, eb)) };
}

pub unsafe fn col_shred_create_for_try(
    mcxt: *mut HostMemCtx,
    desc: *const c_void,
    natts: c_int,
    paths: *const c_char,
    out: *mut *mut SiftColShredAdapter,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut bad_key = [0; 256];
    let a = unsafe {
        sift_rs_col_shred_create_for(mcxt, desc, natts, paths, bad_key.as_mut_ptr(), 256)
    };
    if a.is_null() {
        let bk = unsafe { core::ffi::CStr::from_ptr(bad_key.as_ptr()) }.to_string_lossy();
        let msg = std::ffi::CString::new(std::format!(
            "the paths option names \"{bk}\", which is not a jsonb column of the index"
        ))
        .unwrap();
        let hint = c"A path starts with the name of an indexed jsonb column.";
        return unsafe { sift_r3_raise_err_try(1, msg.as_ptr(), ptr::null(), hint.as_ptr(), eb) };
    }
    unsafe { *out = a };
    SiftStatus::Ok
}

pub unsafe fn col_shred_create_try(
    mcxt: *mut HostMemCtx,
    index: *const c_void,
    present: u32,
    out: *mut *mut SiftColShredAdapter,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut desc = ptr::null();
    let mut natts = 0;
    let paths = unsafe { sift_rs_col_shred_index_paths(index, &mut desc, &mut natts) };
    if paths.is_null() {
        unsafe { *out = ptr::null_mut() };
        return SiftStatus::Ok;
    }
    let dup = match unsafe { cm_pstrdup(paths, eb) } {
        Ok(p) => p,
        Err(s) => return s,
    };
    let mut a = ptr::null_mut();
    crate::try_status!(unsafe { col_shred_create_for_try(mcxt, desc, natts, dup, &mut a, eb) });
    unsafe {
        sift_rs_col_shred_add_present(a, present);
        *out = a;
    }
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shred_create_for(
    mcxt: *mut HostMemCtx,
    desc: *const c_void,
    natts: c_int,
    paths: *const c_char,
) -> *mut SiftColShredAdapter {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            col_shred_create_for_try(mcxt, desc, natts, paths, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shred_create(
    mcxt: *mut HostMemCtx,
    index: *const c_void,
    present: u32,
) -> *mut SiftColShredAdapter {
    unsafe {
        pg_rs_call_out(index as *mut c_void, ptr::null_mut(), |out, eb| {
            col_shred_create_try(mcxt, index, present, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shred_row_rc(
    a: *mut SiftColShredAdapter,
    values: *const usize,
    isnull: *const bool,
    row: *mut c_void,
    first: *const c_int,
    mcxt: *mut HostMemCtx,
    rc: *mut c_void,
) {
    let mut frame = core::mem::MaybeUninit::<crate::host::types::CSiftFfiFrame>::uninit();
    unsafe { crate::sift_ffi_frame_push(frame.as_mut_ptr(), ptr::null_mut()) };
    let ok = unsafe { sift_rs_col_shred_row_rc(a, values, isnull, row.cast(), first, mcxt, rc) };
    unsafe { crate::sift_ffi_frame_pop(frame.as_mut_ptr()) };
    if !ok {
        let saved = unsafe { (*frame.as_ptr()).saved_err };
        if !saved.is_null() {
            unsafe {
                crate::pg::externs::sift_pg_raise_status(
                    frame.as_mut_ptr().cast(),
                    SiftStatus::ErrInvalidParam,
                    ptr::null(),
                );
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shred_row(
    a: *mut SiftColShredAdapter,
    values: *const usize,
    isnull: *const bool,
    row: *mut c_void,
    first: *const c_int,
    mcxt: *mut HostMemCtx,
) {
    unsafe { sift_col_shred_row_rc(a, values, isnull, row, first, mcxt, ptr::null_mut()) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_held_int(p: *const c_char, len: u32, out: *mut i64) -> bool {
    let rc = unsafe { crate::shred::exports::sift_rs_shred_held_int(p, len, out) };
    if rc < 0 {
        unsafe {
            crate::pg_rs_call(ptr::null_mut(), |eb| {
                let mut c = CpgCall::default();
                c.u[0] = u64::from(len);
                sh_op(12, &mut c, eb)
            });
        }
    }
    rc > 0
}
