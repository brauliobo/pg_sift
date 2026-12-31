use crate::am::relation_access::{attribute_info, cm_pstrdup, cm_rel_info, sift_r3_raise_err_try};
use crate::host::f2_store::sift_rs_shred_spec_parse;
use crate::host::sys::{
    sift_rs_col_shred_add_present, sift_rs_col_shred_create_for, sift_rs_col_shred_index_paths,
    sift_rs_col_shred_row_rc,
};
use crate::host::types::{CSiftShredSpec, SiftColShredAdapter, SlotData, SpecColInfo, SpecGroupInfo};
use crate::leaves::values;
use crate::shred::abi::{CSiftShred, CSiftShredLimits};
use crate::shred::core::ShredKeyAction;
use crate::shred::host::{
    JbNumeric, JbVal, SIFT_COL_PRESENT_NONE, SIFT_COL_PRESENT_NULLABLE, SIFT_SHRED_MAP, SIFT_SHRED_RECHECK_BYTES,
    SIFT_SHRED_RECHECK_ELEMS, SIFT_SHRED_SKIP,
};
use crate::shred::pg::{CR3ArrElem, sift_rs_shred_array, sift_rs_shred_value_rc};
use crate::shred::recheck::CSiftShredRecheck;
use crate::views::ShredSpecView;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::JSONBOID;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{host_out, opt_slice, write_opt};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef, pg_try};

pub(crate) fn sift_r3_recheck_value_text(v: JbVal<'_>) -> Result<*mut c_char, SiftError> {
    let cr3 = v.to_cr3();
    // SAFETY: `cr3` borrows validated slices inside a detoasted PG `Jsonb` for this call.
    host_out(ptr::null_mut(), |o, eb| unsafe {
        values::sift_cm_recheck_value_text(ptr::from_ref(&cr3).cast_mut().cast(), o, eb)
    })
    .map(|p| p.cast())
}

pub(crate) fn sift_r3_recheck_numeric_int8(num: JbNumeric<'_>) -> (i64, bool) {
    let (mut out, mut err_flag) = (0i64, false);
    // SAFETY: `num` is a validated detoasted PG `Numeric`.
    unsafe { values::sift_cm_recheck_numeric_int8(num.as_ptr().cast_mut().cast(), &mut out, &mut err_flag) };
    (out, err_flag)
}

pub unsafe fn sift_flip7_jsonb_desc_attr_info(
    desc: *const sift_abi::PgTupleDesc,
    attno: c_int,
    is_jsonb: &mut bool,
    is_array: &mut bool,
) -> *const c_char {
    // SAFETY: caller guarantees `desc` is a valid `TupleDesc` and `attno` is in range.
    unsafe {
        let aq = attribute_info(desc.cast_mut().cast(), attno as i16);
        *is_jsonb = aq.type_oid == JSONBOID;
        *is_array = values::sift_cm_jsonb_desc_attr_info(u64::from(aq.type_oid));
        aq.name
    }
}

pub unsafe fn sift_flip7_jsonb_spec_parse(
    mcxt: *mut HostMemCtx,
    cleaned: *const c_char,
    ncols_out: &mut c_int,
    ngroups_out: &mut c_int,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: caller guarantees `mcxt` is a valid `MemoryContext` and `cleaned` is a valid C string.
    unsafe {
        let cx = McxtRef::from_raw(mcxt);
        let mut spec = ptr::null_mut();
        cx.switch(|| sift_pg_base::host_result!(sift_rs_shred_spec_parse(cleaned, true, &mut spec)))?;
        let sp = &*spec;
        (*ncols_out, *ngroups_out) = (sp.ncols, sp.ngroups);
        Ok(spec.cast())
    }
}

pub unsafe fn sift_flip7_jsonb_spec_col(spec: *const CSiftShredSpec, c: c_int, out: &mut SpecColInfo) {
    // SAFETY: caller guarantees `spec` is valid and `c < spec.ncols`.
    let col = &unsafe { ShredSpecView::from_ref(&*spec) }.cols[c as usize];
    *out = SpecColInfo { name: col.name, shred_type: col.ty, group: col.group };
}

pub unsafe fn sift_flip7_jsonb_spec_group(spec: *const CSiftShredSpec, g: c_int, out: &mut SpecGroupInfo) {
    // SAFETY: caller guarantees `spec` is valid and `g < spec.ngroups`.
    let grp = &unsafe { ShredSpecView::from_ref(&*spec) }.groups[g as usize];
    *out = SpecGroupInfo { name: grp.name, kind: grp.kind, ncols: grp.ncols, cols: grp.cols };
}

pub unsafe fn sift_flip7_jsonb_index_desc(
    index: &sift_abi::HostRel,
    natts_out: *mut c_int,
) -> *const sift_abi::PgTupleDesc {
    // SAFETY: `index` is a valid open `Relation` and `natts_out` is null or writable.
    unsafe {
        let info = cm_rel_info(index.as_ptr().cast());
        write_opt(natts_out, info.natts as c_int);
        info.desc.cast()
    }
}

pub unsafe fn sift_flip7_jsonb_present_mask(index: &sift_abi::HostRel, which: c_int, no_present: bool) -> u32 {
    if which == SIFT_COL_PRESENT_NONE || (which == SIFT_COL_PRESENT_NULLABLE && no_present) {
        return 0;
    }
    // SAFETY: `index` is a valid open `Relation` with `info.natts` keys and descriptor attributes.
    unsafe {
        let info = cm_rel_info(index.as_ptr().cast());
        let mut mask = 0u32;
        for (i, &col) in opt_slice(info.keys, (info.natts as usize).min(31)).iter().enumerate() {
            if attribute_info(info.desc, (i + 1) as i16).type_oid != JSONBOID {
                continue;
            }
            let mut nl = true;
            if which == SIFT_COL_PRESENT_NULLABLE && col != 0 {
                values::sift_cm_jsonb_present_mask(u64::from(info.heap_oid), i64::from(col), &mut nl);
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
    spec: *mut CSiftShredSpec,
    keep_payloads: bool,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: caller guarantees `mcxt` and `spec` are valid and outlive the returned shredder.
    unsafe {
        let cx = McxtRef::from_raw(mcxt);
        let mut sh = cx.switch(|| CSiftShred::create(spec.cast_const(), None, true))?;
        if sh.spec().groups.iter().skip(1).any(|grp| grp.kind == SIFT_SHRED_MAP) {
            let (sh_mcxt, sh_ptr) = (sh.mcxt_ptr(), ptr::from_mut(&mut *sh));
            pg_try(|eb| values::sift_cm_jsonb_shred_ensure(sh_mcxt.cast(), sh_ptr.cast(), eb))?;
        }
        if keep_payloads {
            sh.enable_jsonb_payloads();
        }
        Ok(sh.into_raw().cast())
    }
}

pub unsafe fn sift_flip7_jsonb_shred_set_pay_fn(sh: *mut CSiftShred) {
    // SAFETY: caller guarantees `sh` is a valid live `CSiftShred`.
    if let Some(sh) = unsafe { sh.as_mut() } {
        sh.enable_jsonb_payloads();
    }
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
) -> Result<(), SiftError> {
    // SAFETY: caller guarantees `mcxt`, `sh_p`, nullable `rc`, and all `natts`-length arrays are valid.
    unsafe {
        let cx = McxtRef::from_raw(mcxt);
        let Some(sh) = sh_p.as_mut() else {
            return Err(SiftError::invalid("null shredder"));
        };
        let mut rc_opt = CSiftShredRecheck::from_raw_mut(rc);
        let has_rc = rc_opt.is_some();
        let n = natts.max(0) as usize;
        let (has_leaves_sl, isnull_sl, names_sl, is_array_sl, values_sl) = (
            opt_slice(has_leaves, n),
            opt_slice(isnull, n),
            opt_slice(names, n),
            opt_slice(is_array, n),
            opt_slice(values, n),
        );
        cx.switch(|| {
            sh.with_recheck_limits(has_rc, SIFT_SHRED_RECHECK_ELEMS, SIFT_SHRED_RECHECK_BYTES, |sh| {
                *text_out = ptr::null();
                if let Some(rc_ref) = rc_opt.as_deref_mut() {
                    rc_ref.begin();
                }
                sh.begin()?;
                let _ = sh.enter(false)?;
                sh.in_row();
                for i in 0..n {
                    if !has_leaves_sl[i] || isnull_sl[i] {
                        continue;
                    }
                    let k = sh.key(sift_pg_base::cstr::cstr_bytes(names_sl[i]))?;
                    if k == ShredKeyAction::Skip {
                        continue;
                    }
                    sh.clear_event();
                    let mut value = ptr::null_mut();
                    pg_try(|eb| {
                        values::sift_cm_jsonb_shred_row_fill(is_array_sl[i], values_sl[i] as u64, &mut value, eb)
                    })?;
                    if is_array_sl[i] {
                        sift_rs_shred_array(sh, value)?;
                    } else {
                        sift_rs_shred_value_rc(sh, value, rc_opt.as_deref_mut())?;
                    }
                    if k == ShredKeyAction::Stop {
                        break;
                    }
                }
                sh.leave();
                sh.finish()?;
                let tbytes = sh.text_bytes();
                if !tbytes.is_empty() {
                    *text_out = cx.alloc_slice(tbytes)?.as_ptr().cast();
                }
                Ok(())
            })
        })
    }
}

pub unsafe fn sift_flip7_jsonb_doc_slot(sh: *const CSiftShred, col: c_int, idx: u32, out: &mut SlotData) {
    // SAFETY: caller guarantees `sh` is valid and `(col, idx)` is in bounds.
    unsafe {
        let Some(sh) = sh.as_ref() else { return };
        let i = idx as usize;
        let c = sh.col(col as usize, i + 1);
        let val = c.val[i];
        *out = SlotData {
            state: c.state[i],
            tag: c.tag[i],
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
    // SAFETY: caller guarantees `sh` is valid and `grp` is in bounds.
    if let Some(sh) = unsafe { sh.as_ref() } {
        let g = sh.group(grp as usize);
        *n_out = g.n;
        *lstate_out = g.lstate.first().copied().unwrap_or(0);
        *ltag_out = g.ltag.first().copied().unwrap_or(0);
    }
}

pub unsafe fn sift_flip7_jsonb_doc_group_key(
    sh_p: *const CSiftShred,
    grp: c_int,
    idx: u32,
    len_out: &mut u32,
) -> *const c_char {
    // SAFETY: caller guarantees `sh_p` is valid and `(grp, idx)` is in bounds.
    let Some(sh) = (unsafe { sh_p.as_ref() }) else { return ptr::null() };
    let Some(&id) = sh.group(grp as usize).keyids.get(idx as usize) else { return ptr::null() };
    let Some(bytes) = sh.dict_key(id) else { return ptr::null() };
    *len_out = bytes.len() as u32;
    bytes.as_ptr().cast()
}

pub unsafe fn sift_flip7_jsonb_doc_pay(
    sh_p: *const CSiftShred,
    key: i32,
    slot: u32,
    len_out: &mut u32,
    tag_out: &mut u8,
) -> *const c_char {
    // SAFETY: caller guarantees `sh_p` is valid.
    let Some((bytes, tag)) = (unsafe { sh_p.as_ref() }).and_then(|sh| sh.doc().find_pay(key, slot)) else {
        return ptr::null();
    };
    *len_out = bytes.len() as u32;
    *tag_out = tag;
    bytes.as_ptr().cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_create(
    spec: *const CSiftShredSpec,
    limits: *const CSiftShredLimits,
    cached: bool,
) -> *mut CSiftShred {
    // SAFETY: C caller guarantees `spec` outlives the shredder and `limits` is null or readable.
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = CSiftShred::create(spec, limits.as_ref(), cached)?.into_raw();
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_begin(sh: *mut CSiftShred) {
    // SAFETY: C caller guarantees `sh` is valid.
    unsafe { pg_global::result(|| sh.as_mut().map_or(Ok(()), CSiftShred::begin)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_key(sh: *mut CSiftShred, key: *const c_char, len: c_int) -> c_int {
    // SAFETY: C caller guarantees `sh` is valid and `key` has `len` readable bytes.
    unsafe {
        pg_global::result_out(SIFT_SHRED_SKIP, |out| {
            if let Some(sh) = sh.as_mut() {
                *out = sh.key(opt_slice(key.cast::<u8>(), len.max(0) as usize))?.to_c_int();
            }
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_enter(sh: *mut CSiftShred, is_array: bool) -> bool {
    // SAFETY: C caller guarantees `sh` is valid.
    unsafe {
        pg_global::result_out(false, |out| {
            if let Some(sh) = sh.as_mut() {
                *out = sh.enter(is_array)?;
            }
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_null(sh: *mut CSiftShred) {
    // SAFETY: C caller guarantees `sh` is valid.
    unsafe { pg_global::result(|| sh.as_mut().map_or(Ok(()), CSiftShred::null)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_bool(sh: *mut CSiftShred, b: bool) {
    // SAFETY: C caller guarantees `sh` is valid.
    unsafe { pg_global::result(|| sh.as_mut().map_or(Ok(()), |sh| sh.bool_val(b))) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_string(sh: *mut CSiftShred, s: *const c_char, len: c_int) {
    // SAFETY: C caller guarantees `sh` is valid and `s` has `len` readable bytes.
    unsafe {
        pg_global::result(|| {
            sh.as_mut().map_or(Ok(()), |sh| sh.string(opt_slice(s.cast::<u8>(), len.max(0) as usize)))
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_number(sh: *mut CSiftShred, text: *const c_char, len: c_int) {
    // SAFETY: C caller guarantees `sh` is valid and `text` is null or has `len` readable bytes.
    unsafe {
        pg_global::result(|| {
            sh.as_mut().map_or(Ok(()), |sh| {
                sh.number((!text.is_null()).then(|| opt_slice(text.cast::<u8>(), len.max(0) as usize)))
            })
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_finish(sh: *mut CSiftShred) {
    // SAFETY: C caller guarantees `sh` is valid.
    unsafe { pg_global::result(|| sh.as_ref().map_or(Ok(()), CSiftShred::finish)) };
}

pub unsafe fn col_shred_create_for_try(
    mcxt: *mut HostMemCtx,
    desc: *const sift_abi::PgTupleDesc,
    natts: c_int,
    paths: *const c_char,
) -> Result<*mut SiftColShredAdapter, SiftError> {
    let mut bad_key = [0; 256];
    // SAFETY: caller guarantees `mcxt`, `desc`, and `paths` are valid; `bad_key` is NUL-terminated on null return.
    unsafe {
        let a = sift_rs_col_shred_create_for(mcxt, desc.cast(), natts, paths, bad_key.as_mut_ptr(), 256)?;
        if a.is_null() {
            let bk = core::ffi::CStr::from_ptr(bad_key.as_ptr()).to_string_lossy();
            let msg = sift_pg_base::cstr::cstring_lossy(std::format!(
                "the paths option names \"{bk}\", which is not a jsonb column of the index"
            ));
            let hint = c"A path starts with the name of an indexed jsonb column.";
            sift_pg_base::host_result!(sift_r3_raise_err_try(1, msg.as_ptr(), ptr::null(), hint.as_ptr(),))?;
        }
        Ok(a)
    }
}

pub unsafe fn col_shred_create_try(
    mcxt: *mut HostMemCtx,
    index: &sift_abi::HostRel,
    present: u32,
) -> Result<*mut SiftColShredAdapter, SiftError> {
    // SAFETY: caller guarantees `mcxt` is valid; `index` is a valid open `Relation`.
    unsafe {
        let (mut desc, mut natts) = (ptr::null(), 0);
        let paths = sift_rs_col_shred_index_paths(index.as_ptr().cast(), &mut desc, &mut natts);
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
    // SAFETY: C caller guarantees `mcxt`, `desc`, and `paths` are valid.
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
    // SAFETY: C caller guarantees all pointers are valid for this call.
    unsafe {
        pg_global::result(|| sift_rs_col_shred_row_rc(a, values, isnull, row.cast(), first, mcxt, rc.cast()));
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
    // SAFETY: C caller guarantees all pointers are valid for this call.
    unsafe { sift_col_shred_row_rc(a, values, isnull, row, first, mcxt, ptr::null_mut()) };
}

pub unsafe extern "C" fn sift_shred_held_int(p: *const c_char, len: u32, out: *mut i64) -> bool {
    // SAFETY: C caller guarantees `p` is null or valid for `len` bytes, and `out` is null or writable.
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
