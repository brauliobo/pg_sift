use crate::am::relation_access::attribute_info;
use crate::am::relation_access::{
    cm_pstrdup, cm_rel_info, sift_cpg_mcxt_switch, sift_cpg_palloc, sift_r3_raise_err_try,
};
use crate::host::f2_store::sift_rs_shred_spec_parse;
use crate::host::sys::{
    sift_rs_col_shred_add_present, sift_rs_col_shred_create_for, sift_rs_col_shred_index_paths,
    sift_rs_col_shred_row_rc,
};
use crate::host::types::{
    CSiftShredSpec, SiftColShredAdapter, SlotData, SpecColInfo, SpecGroupInfo,
};
use crate::leaves::values;
use crate::pg_rs_call_out;
use crate::shred::abi::{CSiftShred, CSiftShredLimits};
use crate::shred::exports::{
    sift_rs_shred_begin, sift_rs_shred_bool, sift_rs_shred_create, sift_rs_shred_enter,
    sift_rs_shred_finish, sift_rs_shred_key, sift_rs_shred_null, sift_rs_shred_number,
    sift_rs_shred_string, sift_shred_in_row, sift_shred_leave, sift_shred_pay,
};
use crate::shred::host::{
    SIFT_COL_PRESENT_NONE, SIFT_COL_PRESENT_NULLABLE, SIFT_SHRED_MAP, SIFT_SHRED_NO_KEY,
    SIFT_SHRED_RECHECK_BYTES, SIFT_SHRED_RECHECK_ELEMS, SIFT_SHRED_SKIP, SIFT_SHRED_STOP,
    sift_shred_pay_jsonb,
};
use crate::shred::pg::{CR3ArrElem, CR3JsonbVal, sift_rs_shred_array, sift_rs_shred_value_rc};
use crate::shred::recheck::{CSiftShredRecheck, sift_shred_recheck_begin};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::JSONBOID;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::pg_result;
pub unsafe fn sift_r3_recheck_value_text(
    v: *const CR3JsonbVal,
    out: &mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c_res = ptr::null_mut();
    let st = unsafe { values::sift_cm_recheck_value_text(v as *mut c_void, &mut c_res, err) };
    if st == SiftStatus::Ok {
        *out = c_res.cast();
    }
    st
}
pub unsafe fn sift_r3_recheck_numeric_int8(num: *const c_void, err_flag: &mut bool) -> i64 {
    let mut c_b0: bool = false;
    let mut c_i0 = 0i64;
    unsafe { values::sift_cm_recheck_numeric_int8(num as *mut c_void, &mut c_i0, &mut c_b0) };
    *err_flag = c_b0;
    c_i0
}
pub unsafe fn sift_flip7_jsonb_desc_attr_info(
    desc: *const c_void,
    attno: c_int,
    is_jsonb: &mut bool,
    is_array: &mut bool,
) -> *const c_char {
    unsafe {
        let aq = attribute_info(desc as *mut c_void, attno as i16);
        let typid = aq.type_oid;
        let qc_res = values::sift_cm_jsonb_desc_attr_info(typid as u64);
        *is_jsonb = typid == JSONBOID;
        *is_array = qc_res;
        aq.name
    }
}
pub unsafe fn sift_flip7_jsonb_spec_parse(
    mcxt: *mut HostMemCtx,
    cleaned: *const c_char,
    ncols_out: &mut c_int,
    ngroups_out: &mut c_int,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe {
        let old = sift_cpg_mcxt_switch(mcxt);
        let mut spec = ptr::null_mut();
        let st = sift_rs_shred_spec_parse(cleaned, true, &mut spec, eb);
        sift_cpg_mcxt_switch(old);
        if st != SiftStatus::Ok {
            return Err(st);
        }
        *ncols_out = (*spec).ncols;
        *ngroups_out = (*spec).ngroups;
        Ok(spec.cast())
    }
}
pub unsafe fn sift_flip7_jsonb_spec_col(spec: *const c_void, c: c_int, out: &mut SpecColInfo) {
    let col = unsafe { &*(*spec.cast::<CSiftShredSpec>()).cols.add(c as usize) };
    *out = SpecColInfo {
        name: col.name,
        shred_type: col.ty,
        group: col.group,
    };
}
pub unsafe fn sift_flip7_jsonb_spec_group(spec: *const c_void, g: c_int, out: &mut SpecGroupInfo) {
    let grp = unsafe { &*(*spec.cast::<CSiftShredSpec>()).groups.add(g as usize) };
    *out = SpecGroupInfo {
        name: grp.name,
        kind: grp.kind,
        ncols: grp.ncols,
        cols: grp.cols,
    };
}
pub unsafe fn sift_flip7_jsonb_index_desc(
    index: *const c_void,
    natts_out: *mut c_int,
) -> *const c_void {
    unsafe {
        let info = cm_rel_info(index.cast_mut().cast());
        *natts_out = info.natts as c_int;
        info.desc
    }
}
pub unsafe fn sift_flip7_jsonb_present_mask(
    index: *const c_void,
    which: c_int,
    no_present: bool,
) -> u32 {
    unsafe {
        if which == SIFT_COL_PRESENT_NONE || (which == SIFT_COL_PRESENT_NULLABLE && no_present) {
            return 0;
        }
        let info = cm_rel_info(index.cast_mut().cast());
        let natts = (info.natts as usize).min(31);
        let (indkeys, mut mask) = (info.keys, 0u32);
        for i in 0..natts {
            let aq = attribute_info(info.desc, (i + 1) as i16);
            if aq.type_oid != 3802 {
                continue;
            }
            let col = *indkeys.add(i);
            let mut nl = true;
            if which == SIFT_COL_PRESENT_NULLABLE && col != 0 {
                let mut qc_res: bool = false;
                values::sift_cm_jsonb_present_mask(
                    u64::from(info.heap_oid),
                    i64::from(col),
                    &mut qc_res,
                );
                nl = qc_res;
            }
            if nl {
                mask |= 1u32 << (i + 1);
            }
        }
        mask
    }
}
pub unsafe fn sift_flip7_jsonb_shred_ensure(
    mcxt: *mut HostMemCtx,
    spec: *mut c_void,
    keep_payloads: bool,
) -> *mut c_void {
    unsafe {
        let old = sift_cpg_mcxt_switch(mcxt);
        let (mut sh, mut eb) = (ptr::null_mut(), SiftErrBuf::default());
        let st = crate::guard::run_ffi(&mut eb, || {
            sift_rs_shred_create(spec.cast(), ptr::null(), true, &mut sh)
        });
        if st == SiftStatus::Ok && !sh.is_null() {
            let sp = &*spec.cast::<CSiftShredSpec>();
            for g in 1..sp.ngroups as usize {
                if (*sp.groups.add(g)).kind == SIFT_SHRED_MAP {
                    let _ = values::sift_cm_jsonb_shred_ensure(
                        { (*sh).mcxt }.cast(),
                        sh.cast(),
                        &mut eb,
                    );
                    break;
                }
            }
            if keep_payloads {
                (*sh).pay_fn = Some(sift_shred_pay_jsonb);
            }
        } else {
            sh = ptr::null_mut();
        }
        sift_cpg_mcxt_switch(old);
        sh.cast()
    }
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
    text_out: &mut *const c_char,
) -> bool {
    unsafe {
        let old = sift_cpg_mcxt_switch(mcxt);
        let sh = &mut *sh_p.cast::<CSiftShred>();
        let (saved_limits, saved_pay) = (sh.limits, sh.pay_fn);
        *text_out = ptr::null();
        if !rc.is_null() {
            sh.limits.max_elems = saved_limits.max_elems.max(SIFT_SHRED_RECHECK_ELEMS);
            sh.limits.max_bytes = saved_limits.max_bytes.max(SIFT_SHRED_RECHECK_BYTES);
            sh.pay_fn = None;
        }
        let (mut eb, mut ok) = (SiftErrBuf::default(), true);
        if !rc.is_null() {
            sift_shred_recheck_begin(rc.cast::<CSiftShredRecheck>());
        }
        if crate::guard::run_ffi(&mut eb, || sift_rs_shred_begin(sh)) != SiftStatus::Ok {
            ok = false;
        }
        let mut entered = false;
        if ok
            && crate::guard::run_ffi(&mut eb, || sift_rs_shred_enter(sh, false, &mut entered))
                != SiftStatus::Ok
        {
            ok = false;
        }
        if ok {
            sift_shred_in_row(sh);
            for i in 0..natts as usize {
                if !*has_leaves.add(i) || *isnull.add(i) {
                    continue;
                }
                let nm = *names.add(i);
                let mut k = SIFT_SHRED_SKIP;
                let nmlen = core::ffi::CStr::from_ptr(nm).to_bytes().len() as c_int;
                if crate::guard::run_ffi(&mut eb, || sift_rs_shred_key(sh, nm, nmlen, &mut k))
                    != SiftStatus::Ok
                {
                    ok = false;
                    break;
                }
                if k == SIFT_SHRED_SKIP {
                    continue;
                }
                sh.ev = ptr::null();
                let dc_b0: bool = *is_array.add(i);
                let mut dc_res = ptr::null_mut();
                if values::sift_cm_jsonb_shred_row_fill(
                    dc_b0,
                    { *values.add(i) } as u64,
                    &mut dc_res,
                    &mut eb,
                ) != SiftStatus::Ok
                {
                    ok = false;
                    break;
                }
                let st = if dc_b0 {
                    sift_rs_shred_array(sh, dc_res, &mut eb)
                } else {
                    crate::guard::run_ffi(&mut eb, || sift_rs_shred_value_rc(sh, dc_res, rc.cast()))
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
            sift_shred_leave(sh);
            if crate::guard::run_ffi(&mut eb, || sift_rs_shred_finish(sh)) != SiftStatus::Ok {
                ok = false;
            }
        }
        if ok && sh.doc.ntext > 0 {
            let mut dst = ptr::null_mut();
            if sift_cpg_palloc(mcxt.cast(), sh.doc.ntext as usize, false, &mut dst, &mut eb)
                == SiftStatus::Ok
            {
                ptr::copy_nonoverlapping(
                    sh.doc.text.cast::<u8>(),
                    dst.cast::<u8>(),
                    sh.doc.ntext as usize,
                );
                *text_out = dst.cast();
            } else {
                ok = false;
            }
        }
        sh.limits = saved_limits;
        sh.pay_fn = saved_pay;
        sift_cpg_mcxt_switch(old);
        ok
    }
}
pub unsafe fn sift_flip7_jsonb_doc_slot(
    sh: *const c_void,
    col: c_int,
    idx: u32,
    out: &mut SlotData,
) {
    unsafe {
        let c = &*(*sh.cast::<CSiftShred>()).doc.col.add(col as usize);
        let i = idx as usize;
        {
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
}
pub unsafe fn sift_flip7_jsonb_doc_group_info(
    sh: *const c_void,
    grp: c_int,
    n_out: &mut u32,
    lstate_out: &mut u8,
    ltag_out: &mut u8,
) {
    unsafe {
        let g = &*(*sh.cast::<CSiftShred>()).doc.grp.add(grp as usize);
        *n_out = g.n;
        *lstate_out = *g.lstate;
        *ltag_out = *g.ltag;
    }
}
pub unsafe fn sift_flip7_jsonb_doc_group_key(
    sh_p: *const c_void,
    grp: c_int,
    idx: u32,
    len_out: &mut u32,
) -> *const c_char {
    unsafe {
        let sh = &*sh_p.cast::<CSiftShred>();
        let id = *(*sh.doc.grp.add(grp as usize)).keyid.add(idx as usize);
        if id == SIFT_SHRED_NO_KEY {
            ptr::null()
        } else {
            crate::host::table::sift_cdict_str(sh.dict, id, len_out)
        }
    }
}
pub unsafe fn sift_flip7_jsonb_doc_pay(
    sh_p: *const c_void,
    key: i32,
    slot: u32,
    len_out: &mut u32,
    tag_out: &mut u8,
) -> *const c_char {
    unsafe {
        let doc = &(*sh_p.cast::<CSiftShred>()).doc;
        sift_shred_pay(doc, key, slot, len_out, tag_out)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_create(
    spec: *const CSiftShredSpec,
    limits: *const CSiftShredLimits,
    cached: bool,
) -> *mut CSiftShred {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), ptr::null_mut(), |out| {
            sift_rs_shred_create(spec, limits, cached, out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_begin(sh: *mut CSiftShred) {
    unsafe { sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_shred_begin(sh)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_key(
    sh: *mut CSiftShred,
    key: *const c_char,
    len: c_int,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), SIFT_SHRED_SKIP, |out| {
            sift_rs_shred_key(sh, key, len, out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_enter(sh: *mut CSiftShred, is_array: bool) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), false, |out| {
            sift_rs_shred_enter(sh, is_array, out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_null(sh: *mut CSiftShred) {
    unsafe { pg_result(ptr::null_mut(), || sift_rs_shred_null(sh)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_bool(sh: *mut CSiftShred, b: bool) {
    unsafe { pg_result(ptr::null_mut(), || sift_rs_shred_bool(sh, b)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_string(sh: *mut CSiftShred, s: *const c_char, len: c_int) {
    unsafe { pg_result(ptr::null_mut(), || sift_rs_shred_string(sh, s, len)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_number(sh: *mut CSiftShred, text: *const c_char, len: c_int) {
    unsafe { pg_result(ptr::null_mut(), || sift_rs_shred_number(sh, text, len)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_finish(sh: *mut CSiftShred) {
    unsafe { sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_shred_finish(sh)) };
}
pub unsafe fn col_shred_create_for_try(
    mcxt: *mut HostMemCtx,
    desc: *const c_void,
    natts: c_int,
    paths: *const c_char,
    out: *mut *mut SiftColShredAdapter,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut bad_key = [0; 256];
        let a = match sift_rs_col_shred_create_for(
            mcxt,
            desc,
            natts,
            paths,
            bad_key.as_mut_ptr(),
            256,
            eb,
        ) {
            Ok(a) => a,
            Err(st) => return st,
        };
        if a.is_null() {
            let bk = core::ffi::CStr::from_ptr(bad_key.as_ptr()).to_string_lossy();
            let msg = std::ffi::CString::new(std::format!(
                "the paths option names \"{bk}\", which is not a jsonb column of the index"
            ))
            .unwrap();
            let hint = c"A path starts with the name of an indexed jsonb column.";
            return sift_r3_raise_err_try(1, msg.as_ptr(), ptr::null(), hint.as_ptr(), eb);
        }
        *out = a;
        SiftStatus::Ok
    }
}
pub unsafe fn col_shred_create_try(
    mcxt: *mut HostMemCtx,
    index: *const c_void,
    present: u32,
    out: &mut *mut SiftColShredAdapter,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut desc, mut natts) = (ptr::null(), 0);
        let paths = sift_rs_col_shred_index_paths(index, &mut desc, &mut natts);
        if paths.is_null() {
            *out = ptr::null_mut();
            return SiftStatus::Ok;
        }
        let dup = match cm_pstrdup(paths, eb) {
            Ok(p) => p,
            Err(s) => return s,
        };
        let mut a = ptr::null_mut();
        crate::try_status!(col_shred_create_for_try(mcxt, desc, natts, dup, &mut a, eb));
        sift_rs_col_shred_add_present(a, present);
        *out = a;
        SiftStatus::Ok
    }
}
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
pub unsafe extern "C" fn sift_col_shred_row_rc(
    a: *mut SiftColShredAdapter,
    values: *const usize,
    isnull: *const bool,
    row: *mut c_void,
    first: *const c_int,
    mcxt: *mut HostMemCtx,
    rc: *mut c_void,
) {
    unsafe {
        let mut frame = core::mem::MaybeUninit::<crate::host::types::CSiftFfiFrame>::uninit();
        crate::sift_ffi_frame_push(frame.as_mut_ptr(), ptr::null_mut());
        let ok = sift_rs_col_shred_row_rc(a, values, isnull, row.cast(), first, mcxt, rc);
        crate::sift_ffi_frame_pop(frame.as_mut_ptr());
        if !ok {
            let saved = (*frame.as_ptr()).saved_err;
            if !saved.is_null() {
                crate::pg::externs::sift_pg_raise_status(
                    frame.as_mut_ptr().cast(),
                    SiftStatus::ErrInvalidParam,
                    ptr::null(),
                );
            }
        }
    }
}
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
    unsafe {
        let rc = crate::shred::exports::sift_rs_shred_held_int(p, len, out);
        if rc < 0 {
            crate::pg_rs_call(ptr::null_mut(), |eb| {
                values::sift_cm_shred_held_int(u64::from(len), eb)
            });
        }
        rc > 0
    }
}
unsafe extern "C" {
    pub fn sift_r3_int8_out(v: i64, out: *mut *mut c_char, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_arr_iter_next(
        it: *mut c_void,
        elem_oid: u32,
        out: *mut CR3ArrElem,
        has_next_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_arr_iter_end(it: *mut c_void);
    #[cfg(feature = "testing")]
    pub fn sift_r3_recheck_init_fmgr(
        mcxt: *mut HostMemCtx,
        spec: *const CSiftShredSpec,
        err_cx_out: *mut *mut HostMemCtx,
        in_fns_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_recheck_save_error(
        err_cx: *mut HostMemCtx,
        code_tag: c_int,
        msg: *const c_char,
        edata_out: *mut *mut sift_abi::PgErrorData,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_recheck_input_call_safe(
        in_fns: *mut c_void,
        col: c_int,
        shred_ty: c_int,
        err_cx: *mut HostMemCtx,
        text: *mut c_char,
        ok_out: *mut bool,
        ival_out: *mut i64,
        fval_out: *mut f64,
        edata_out: *mut *mut sift_abi::PgErrorData,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_recheck_format_type(
        typid: u32,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
unsafe extern "C" {
    pub fn sift_r3_arr_iter_begin(
        arr: *const c_void,
        elem_oid_out: *mut u32,
        it_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_recheck_json_null_cast_raises() -> bool;
}
#[unsafe(no_mangle)]
pub static sift_vtbl_col_shred_jsonb_values: sift_pg_base::FnTable<3> = sift_pg_base::FnTable([
    sift_col_shred_create_for as *const ::core::ffi::c_void,
    sift_col_shred_row as *const ::core::ffi::c_void,
    sift_col_shred_row_rc as *const ::core::ffi::c_void,
]);
