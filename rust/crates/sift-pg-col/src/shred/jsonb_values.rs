use crate::am::relation_access::{
    attribute_info, cm_pstrdup, cm_rel_info, sift_cpg_palloc, sift_r3_raise_err_try,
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
use crate::shred::abi::{CSiftShred, CSiftShredLimits};
use crate::shred::exports::{
    sift_rs_shred_begin, sift_rs_shred_create, sift_rs_shred_enter, sift_rs_shred_finish,
    sift_rs_shred_key, sift_shred_in_row, sift_shred_leave, sift_shred_pay,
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
use sift_pg_base::pg::frame::global as pg_global;
pub unsafe fn sift_r3_recheck_value_text(
    v: *const CR3JsonbVal,
) -> Result<*mut c_char, sift_host::SiftError> {
    sift_pg_base::guard::host_out(ptr::null_mut(), |o, eb| unsafe {
        values::sift_cm_recheck_value_text((v as *mut u8).cast(), o, eb)
    })
    .map(|p| p.cast())
}
pub unsafe fn sift_r3_recheck_numeric_int8(num: *const c_void, err_flag: &mut bool) -> i64 {
    let mut c_b0: bool = false;
    let mut c_i0 = 0i64;
    unsafe { values::sift_cm_recheck_numeric_int8((num as *mut u8).cast(), &mut c_i0, &mut c_b0) };
    *err_flag = c_b0;
    c_i0
}
pub unsafe fn sift_flip7_jsonb_desc_attr_info(
    desc: *const sift_abi::PgTupleDesc,
    attno: c_int,
    is_jsonb: &mut bool,
    is_array: &mut bool,
) -> *const c_char {
    let aq = unsafe { attribute_info((desc as *mut u8).cast(), attno as i16) };
    let typid = aq.type_oid;
    let qc_res = unsafe { values::sift_cm_jsonb_desc_attr_info(typid as u64) };
    *is_jsonb = typid == JSONBOID;
    *is_array = qc_res;
    aq.name
}
pub unsafe fn sift_flip7_jsonb_spec_parse(
    mcxt: *mut HostMemCtx,
    cleaned: *const c_char,
    ncols_out: &mut c_int,
    ngroups_out: &mut c_int,
) -> Result<*mut c_void, sift_host::SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
        let mut spec = ptr::null_mut();
        let res = sift_pg_base::host_result!(sift_rs_shred_spec_parse(cleaned, true, &mut spec));
        drop(_mcxt);
        res?;
        let sp = &*spec;
        *ncols_out = sp.ncols;
        *ngroups_out = sp.ngroups;
        Ok(spec.cast())
    }
}
pub unsafe fn sift_flip7_jsonb_spec_col(
    spec: *const CSiftShredSpec,
    c: c_int,
    out: &mut SpecColInfo,
) {
    unsafe {
        let sp = &*spec;
        let col = &sift_pg_base::guard::opt_slice(sp.cols, sp.ncols.max(0) as usize)[c as usize];
        *out = SpecColInfo {
            name: col.name,
            shred_type: col.ty,
            group: col.group,
        };
    }
}
pub unsafe fn sift_flip7_jsonb_spec_group(
    spec: *const CSiftShredSpec,
    g: c_int,
    out: &mut SpecGroupInfo,
) {
    unsafe {
        let sp = &*spec;
        let grp =
            &sift_pg_base::guard::opt_slice(sp.groups, sp.ngroups.max(0) as usize)[g as usize];
        *out = SpecGroupInfo {
            name: grp.name,
            kind: grp.kind,
            ncols: grp.ncols,
            cols: grp.cols,
        };
    }
}
pub unsafe fn sift_flip7_jsonb_index_desc(
    index: *const sift_abi::HostRel,
    natts_out: *mut c_int,
) -> *const sift_abi::PgTupleDesc {
    let info = unsafe { cm_rel_info(index.cast_mut().cast()) };
    unsafe { *natts_out = info.natts as c_int };
    info.desc.cast()
}
pub unsafe fn sift_flip7_jsonb_present_mask(
    index: *const sift_abi::HostRel,
    which: c_int,
    no_present: bool,
) -> u32 {
    if which == SIFT_COL_PRESENT_NONE || (which == SIFT_COL_PRESENT_NULLABLE && no_present) {
        return 0;
    }
    let info = unsafe { cm_rel_info(index.cast_mut().cast()) };
    let natts = (info.natts as usize).min(31);
    let indkeys = unsafe { sift_pg_base::guard::opt_slice(info.keys, natts) };
    let mut mask = 0u32;
    for (i, &col) in indkeys.iter().enumerate() {
        let aq = unsafe { attribute_info(info.desc, (i + 1) as i16) };
        if aq.type_oid != 3802 {
            continue;
        }
        let mut nl = true;
        if which == SIFT_COL_PRESENT_NULLABLE && col != 0 {
            let mut qc_res: bool = false;
            unsafe {
                values::sift_cm_jsonb_present_mask(
                    u64::from(info.heap_oid),
                    i64::from(col),
                    &mut qc_res,
                )
            };
            nl = qc_res;
        }
        if nl {
            mask |= 1u32 << (i + 1);
        }
    }
    mask
}
pub unsafe fn sift_flip7_jsonb_shred_ensure(
    mcxt: *mut HostMemCtx,
    spec: *mut CSiftShredSpec,
    keep_payloads: bool,
) -> *mut c_void {
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(mcxt) };
    let mut sh = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        crate::guard::run_ffi(&mut eb, || {
            sift_rs_shred_create(spec.cast(), ptr::null(), true, &mut sh)
        })
    };
    if st == SiftStatus::Ok
        && let Some(sh_ref) = unsafe { sift_pg_base::view::opt_mut(sh) }
    {
        let sp = unsafe { &*spec };
        let groups =
            unsafe { sift_pg_base::guard::opt_slice(sp.groups, sp.ngroups.max(0) as usize) };
        for grp in groups.iter().skip(1) {
            if grp.kind == SIFT_SHRED_MAP {
                let _ = unsafe {
                    values::sift_cm_jsonb_shred_ensure(sh_ref.mcxt.cast(), sh.cast(), &mut eb)
                };
                break;
            }
        }
        if keep_payloads {
            sh_ref.pay_fn = Some(sift_shred_pay_jsonb);
        }
    } else {
        sh = ptr::null_mut();
    }
    sh.cast()
}
pub unsafe fn sift_flip7_jsonb_shred_set_pay_fn(sh: *mut CSiftShred) {
    unsafe { &mut *sh }.pay_fn = Some(sift_shred_pay_jsonb);
}
#[derive(Debug)]
pub struct SiftFlip7JsonbShredRowFillArgs<'a0> {
    pub sh_p: *mut CSiftShred,
    pub mcxt: *mut HostMemCtx,
    pub natts: c_int,
    pub names: *const *const c_char,
    pub has_leaves: *const bool,
    pub is_array: *const bool,
    pub values: *const usize,
    pub isnull: *const bool,
    pub rc: *mut CSiftShredRecheck,
    pub text_out: &'a0 mut *const c_char,
}
pub unsafe fn sift_flip7_jsonb_shred_row_fill(
    SiftFlip7JsonbShredRowFillArgs {
        sh_p,
        mcxt,
        natts,
        names,
        has_leaves,
        is_array,
        values,
        isnull,
        rc,
        text_out,
    }: SiftFlip7JsonbShredRowFillArgs<'_>,
) -> bool {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
        let sh = &mut *sh_p.cast::<CSiftShred>();
        let saved_limits = sh.limits;
        let saved_pay = sh.pay_fn;
        *text_out = ptr::null();
        if !rc.is_null() {
            sh.limits.max_elems = saved_limits.max_elems.max(SIFT_SHRED_RECHECK_ELEMS);
            sh.limits.max_bytes = saved_limits.max_bytes.max(SIFT_SHRED_RECHECK_BYTES);
            sh.pay_fn = None;
        }
        let mut eb = SiftErrBuf::default();
        let mut ok = true;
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
            let n = natts.max(0) as usize;
            let has_leaves_sl = sift_pg_base::guard::opt_slice(has_leaves, n);
            let isnull_sl = sift_pg_base::guard::opt_slice(isnull, n);
            let names_sl = sift_pg_base::guard::opt_slice(names, n);
            let is_array_sl = sift_pg_base::guard::opt_slice(is_array, n);
            let values_sl = sift_pg_base::guard::opt_slice(values, n);
            for i in 0..n {
                if !has_leaves_sl[i] || isnull_sl[i] {
                    continue;
                }
                let nm = names_sl[i];
                let mut k = SIFT_SHRED_SKIP;
                let nmlen = sift_pg_base::cstr::cstr_bytes(nm).len() as c_int;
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
                let dc_b0: bool = is_array_sl[i];
                let mut dc_res = ptr::null_mut();
                if values::sift_cm_jsonb_shred_row_fill(
                    dc_b0,
                    values_sl[i] as u64,
                    &mut dc_res,
                    &mut eb,
                ) != SiftStatus::Ok
                {
                    ok = false;
                    break;
                }
                let res = if dc_b0 {
                    sift_rs_shred_array(sh, dc_res)
                } else {
                    sift_rs_shred_value_rc(sh, dc_res, rc.cast())
                };
                if res.is_err() {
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
                sift_pg_base::guard::copy_opt(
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
        ok
    }
}
pub unsafe fn sift_flip7_jsonb_doc_slot(
    sh: *const CSiftShred,
    col: c_int,
    idx: u32,
    out: &mut SlotData,
) {
    unsafe {
        let sh_ref = &*sh;
        let cu = col as usize;
        let c = &sift_pg_base::guard::opt_slice(sh_ref.doc.col, cu + 1)[cu];
        let i = idx as usize;
        let val = sift_pg_base::guard::opt_slice(c.val, i + 1)[i];
        *out = SlotData {
            state: sift_pg_base::guard::opt_slice(c.state, i + 1)[i],
            tag: sift_pg_base::guard::opt_slice(c.tag, i + 1)[i],
            val_i: val.i,
            val_f: val.f,
            str_off: val.s.off,
            str_len: val.s.len,
        };
    }
}
pub unsafe fn sift_flip7_jsonb_doc_group_info(
    sh: *const CSiftShred,
    grp: c_int,
    n_out: &mut u32,
    lstate_out: &mut u8,
    ltag_out: &mut u8,
) {
    unsafe {
        let sh_ref = &*sh;
        let gu = grp as usize;
        let g = &sift_pg_base::guard::opt_slice(sh_ref.doc.grp, gu + 1)[gu];
        *n_out = g.n;
        *lstate_out = *g.lstate;
        *ltag_out = *g.ltag;
    }
}
pub unsafe fn sift_flip7_jsonb_doc_group_key(
    sh_p: *const CSiftShred,
    grp: c_int,
    idx: u32,
    len_out: &mut u32,
) -> *const c_char {
    unsafe {
        let sh = &*sh_p;
        let gu = grp as usize;
        let iu = idx as usize;
        let g = &sift_pg_base::guard::opt_slice(sh.doc.grp, gu + 1)[gu];
        let id = sift_pg_base::guard::opt_slice(g.keyid, iu + 1)[iu];
        if id == SIFT_SHRED_NO_KEY {
            ptr::null()
        } else {
            crate::host::table::sift_cdict_str(sh.dict, id, len_out)
        }
    }
}
pub unsafe fn sift_flip7_jsonb_doc_pay(
    sh_p: *const CSiftShred,
    key: i32,
    slot: u32,
    len_out: &mut u32,
    tag_out: &mut u8,
) -> *const c_char {
    let doc = unsafe { &(*sh_p.cast::<CSiftShred>()).doc };
    unsafe { sift_shred_pay(doc, key, slot, len_out, tag_out) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_create(
    spec: *const CSiftShredSpec,
    limits: *const CSiftShredLimits,
    cached: bool,
) -> *mut CSiftShred {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            sift_rs_shred_create(spec, limits, cached, out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_begin(sh: *mut CSiftShred) {
    unsafe { pg_global::result(|| sift_rs_shred_begin(sh)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_key(
    sh: *mut CSiftShred,
    key: *const c_char,
    len: c_int,
) -> c_int {
    unsafe { pg_global::result_out(SIFT_SHRED_SKIP, |out| sift_rs_shred_key(sh, key, len, out)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_enter(sh: *mut CSiftShred, is_array: bool) -> bool {
    unsafe { pg_global::result_out(false, |out| sift_rs_shred_enter(sh, is_array, out)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_null(sh: *mut CSiftShred) {
    unsafe { pg_global::result(|| crate::shred::core::shred_null_impl(sh)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_bool(sh: *mut CSiftShred, b: bool) {
    unsafe { pg_global::result(|| crate::shred::core::shred_bool_impl(sh, b)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_string(sh: *mut CSiftShred, s: *const c_char, len: c_int) {
    unsafe { pg_global::result(|| crate::shred::core::shred_string_impl(sh, s, len)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_number(sh: *mut CSiftShred, text: *const c_char, len: c_int) {
    unsafe { pg_global::result(|| crate::shred::core::shred_number_impl(sh, text, len)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_finish(sh: *mut CSiftShred) {
    unsafe { pg_global::result(|| sift_rs_shred_finish(sh)) };
}
pub unsafe fn col_shred_create_for_try(
    mcxt: *mut HostMemCtx,
    desc: *const sift_abi::PgTupleDesc,
    natts: c_int,
    paths: *const c_char,
) -> Result<*mut SiftColShredAdapter, sift_host::SiftError> {
    let mut bad_key = [0; 256];
    let a = unsafe {
        sift_rs_col_shred_create_for(mcxt, desc.cast(), natts, paths, bad_key.as_mut_ptr(), 256)
    }?;
    if a.is_null() {
        let bk = unsafe { core::ffi::CStr::from_ptr(bad_key.as_ptr()) }.to_string_lossy();
        let msg = sift_pg_base::cstr::cstring_lossy(std::format!(
            "the paths option names \"{bk}\", which is not a jsonb column of the index"
        ));
        let hint = c"A path starts with the name of an indexed jsonb column.";
        unsafe {
            sift_pg_base::host_result!(sift_r3_raise_err_try(
                1,
                msg.as_ptr(),
                ptr::null(),
                hint.as_ptr(),
            ))?;
        }
    }
    Ok(a)
}
pub unsafe fn col_shred_create_try(
    mcxt: *mut HostMemCtx,
    index: *const sift_abi::HostRel,
    present: u32,
) -> Result<*mut SiftColShredAdapter, sift_host::SiftError> {
    unsafe {
        let (mut desc, mut natts) = (ptr::null(), 0);
        let paths = sift_rs_col_shred_index_paths(index.cast(), &mut desc, &mut natts);
        if paths.is_null() {
            return Ok(ptr::null_mut());
        }
        let dup = cm_pstrdup(paths)?;
        let a = col_shred_create_for_try(mcxt, desc, natts, dup)?;
        sift_rs_col_shred_add_present(a, present);
        Ok(a)
    }
}
pub unsafe extern "C" fn sift_col_shred_create_for(
    mcxt: *mut HostMemCtx,
    desc: *const sift_abi::PgTupleDesc,
    natts: c_int,
    paths: *const c_char,
) -> *mut SiftColShredAdapter {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = col_shred_create_for_try(mcxt, desc, natts, paths)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_shred_row_rc(
    a: *mut SiftColShredAdapter,
    values: *const usize,
    isnull: *const bool,
    row: *mut sift_abi::handles::SiftColRow,
    first: *const c_int,
    mcxt: *mut HostMemCtx,
    rc: *mut sift_abi::handles::SiftShredRecheck,
) {
    unsafe {
        let mut frame = core::mem::MaybeUninit::<crate::host::types::CSiftFfiFrame>::uninit();
        crate::sift_ffi_frame_push(frame.as_mut_ptr(), ptr::null_mut());
        let ok = sift_rs_col_shred_row_rc(a, values, isnull, row.cast(), first, mcxt, rc.cast());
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
    row: *mut sift_abi::handles::SiftColRow,
    first: *const c_int,
    mcxt: *mut HostMemCtx,
) {
    unsafe { sift_col_shred_row_rc(a, values, isnull, row, first, mcxt, ptr::null_mut()) };
}
pub unsafe extern "C" fn sift_shred_held_int(p: *const c_char, len: u32, out: *mut i64) -> bool {
    unsafe {
        let rc = crate::shred::exports::sift_rs_shred_held_int(p, len, out);
        if rc < 0 {
            pg_global::call(|eb| values::sift_cm_shred_held_int(u64::from(len), eb));
        }
        rc > 0
    }
}
unsafe extern "C" {
    pub fn sift_r3_arr_iter_end(it: *mut c_void);
    #[cfg(feature = "testing")]
    pub fn sift_r3_recheck_init_fmgr(
        mcxt: *mut HostMemCtx,
        spec: *const CSiftShredSpec,
        err_cx_out: *mut *mut HostMemCtx,
        in_fns_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
sift_pg_base::pg_status! {
    pub fn sift_r3_int8_out(v: i64, out: *mut *mut c_char);
    pub fn sift_r3_arr_iter_next(it: *mut c_void, elem_oid: u32, out: *mut CR3ArrElem, has_next_out: *mut bool);
    pub fn sift_r3_recheck_save_error(err_cx: *mut HostMemCtx, code_tag: c_int, msg: *const c_char, edata_out: *mut *mut sift_abi::PgErrorData);
    pub fn sift_r3_recheck_input_call_safe(in_fns: *mut c_void, col: c_int, shred_ty: c_int, err_cx: *mut HostMemCtx, text: *mut c_char, ok_out: *mut bool, ival_out: *mut i64, fval_out: *mut f64, edata_out: *mut *mut sift_abi::PgErrorData);
    pub fn sift_r3_recheck_format_type(typid: u32, out: *mut *mut c_char);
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
