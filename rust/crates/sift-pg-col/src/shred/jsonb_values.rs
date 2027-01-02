use crate::am::relation_access::{attribute_info, cm_pstrdup, sift_r3_raise_err_try};
use crate::host::f2_store::sift_rs_shred_spec_parse;
use crate::host::sys::{
    sift_rs_col_shred_add_present, sift_rs_col_shred_create_for, sift_rs_col_shred_index_paths,
    sift_rs_col_shred_row_rc,
};
use crate::host::types::{CSiftShredSpec, ShredAttr, SiftColShredAdapter};
use crate::leaves::values;
use crate::shred::abi::{CSiftShred, CSiftShredLimits};
use crate::shred::core::ShredKeyAction;
use crate::shred::host::{
    JbContainer, JbNumeric, SIFT_COL_PRESENT_NONE, SIFT_COL_PRESENT_NULLABLE, SIFT_SHRED_MAP, SIFT_SHRED_RECHECK_BYTES,
    SIFT_SHRED_RECHECK_ELEMS, SIFT_SHRED_SKIP,
};
use crate::shred::pg::{CR3ArrElem, shred_value_rc, sift_rs_shred_array};
use crate::shred::recheck::CSiftShredRecheck;
use crate::views::ShredSpecView;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::pg::JSONBOID;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef, pg_try};

pub(crate) fn sift_r3_recheck_numeric_int8(num: JbNumeric<'_>) -> (i64, bool) {
    crate::leaves::safe::recheck_numeric_int8(num)
}

pub fn sift_flip7_jsonb_desc_attr_info(desc: &sift_abi::PgTupleDesc, attno: c_int) -> Option<(&CStr, bool)> {
    unsafe {
        let aq = attribute_info(ptr::from_ref(desc).cast_mut().cast(), attno as i16);
        let array = values::sift_cm_jsonb_desc_attr_info(u64::from(aq.type_oid));
        (!aq.name.is_null() && (aq.type_oid == JSONBOID || array)).then(|| (CStr::from_ptr(aq.name), array))
    }
}

pub fn sift_flip7_jsonb_spec_parse<'a>(cx: McxtRef<'a>, cleaned: &CStr) -> Result<ShredSpecView<'a>, SiftError> {
    unsafe {
        let mut spec = ptr::null_mut();
        cx.switch(|| sift_pg_base::host_result!(sift_rs_shred_spec_parse(cleaned.as_ptr(), true, &mut spec)))?;
        Ok(ShredSpecView::from_ref(spec.as_ref().ok_or_else(|| SiftError::invalid("null shred spec"))?))
    }
}

pub fn sift_flip7_jsonb_index_desc(index: &sift_abi::HostRel) -> (&sift_abi::PgTupleDesc, c_int) {
    unsafe {
        let info = crate::am::relation_access::rel_info(index);
        (&*info.desc.cast(), info.natts as c_int)
    }
}

pub fn sift_flip7_jsonb_present_mask(index: &sift_abi::HostRel, which: c_int, no_present: bool) -> u32 {
    if which == SIFT_COL_PRESENT_NONE || (which == SIFT_COL_PRESENT_NULLABLE && no_present) {
        return 0;
    }
    // SAFETY: `index` is a valid open `Relation` with `info.natts` keys and descriptor attributes.
    unsafe {
        let info = crate::am::relation_access::rel_info(index);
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

pub fn sift_flip7_jsonb_shred_ensure<'a>(
    cx: McxtRef<'a>,
    spec: &'a CSiftShredSpec,
    keep_payloads: bool,
) -> Result<crate::shred::abi::OwnedShred<'a>, SiftError> {
    unsafe {
        let mut owner = cx.switch(|| CSiftShred::create(Some(spec), None, true))?;
        let sh = owner.in_place();
        if sh.spec().groups().iter().skip(1).any(|grp| grp.kind == SIFT_SHRED_MAP) {
            let (sh_mcxt, sh_ptr) = (sh.context().as_ptr(), ptr::from_mut(sh));
            pg_try(|eb| values::sift_cm_jsonb_shred_ensure(sh_mcxt.cast(), sh_ptr.cast(), eb))?;
        }
        if keep_payloads {
            sh.enable_jsonb_payloads();
        }
        Ok(owner)
    }
}

pub fn sift_flip7_jsonb_shred_row_fill<'cx>(
    sh: &mut CSiftShred,
    cx: McxtRef<'cx>,
    attrs: &[ShredAttr],
    values: &[usize],
    isnull: &[bool],
    mut rc_opt: Option<&mut CSiftShredRecheck>,
) -> Result<&'cx [u8], SiftError> {
    let has_rc = rc_opt.is_some();
    unsafe {
        cx.switch(|| {
            sh.with_recheck_limits(has_rc, SIFT_SHRED_RECHECK_ELEMS, SIFT_SHRED_RECHECK_BYTES, |sh| {
                if let Some(rc_ref) = rc_opt.as_deref_mut() {
                    rc_ref.begin();
                }
                sh.begin()?;
                let _ = sh.enter(false)?;
                sh.in_row();
                for (i, at) in attrs.iter().enumerate() {
                    if at.n <= 0 || isnull[i] {
                        continue;
                    }
                    let k = sh.key(sift_pg_base::cstr::cstr_bytes(at.name))?;
                    if k == ShredKeyAction::Skip {
                        continue;
                    }
                    sh.clear_event();
                    let mut value = ptr::null_mut();
                    pg_try(|eb| values::sift_cm_jsonb_shred_row_fill(at.array, values[i] as u64, &mut value, eb))?;
                    if at.array {
                        let array =
                            PgRef::from_raw(value.cast()).ok_or_else(|| SiftError::invalid("null array pointer"))?;
                        sift_rs_shred_array(sh, array)?;
                    } else {
                        let cont = JbContainer::from_pg_jsonb(PgRef::from_raw(value.cast()))?;
                        shred_value_rc(sh, cont, rc_opt.as_deref_mut())?;
                    }
                    if k == ShredKeyAction::Stop {
                        break;
                    }
                }
                sh.leave();
                sh.finish()?;
                let tbytes = sh.text_bytes();
                if tbytes.is_empty() {
                    return Ok(&[][..]);
                }
                Ok(&*cx.alloc_slice(tbytes)?)
            })
        })
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_shred_create(
    spec: Option<&CSiftShredSpec>,
    limits: Option<&CSiftShredLimits>,
    cached: bool,
) -> *mut CSiftShred {
    crate::common::global_entry_out(ptr::null_mut(), || Ok(CSiftShred::create(spec, limits, cached)?.into_raw()))
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_shred_begin(sh: Option<&mut CSiftShred>) {
    crate::common::global_entry(|| sh.map_or(Ok(()), CSiftShred::begin));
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
pub extern "C" fn sift_shred_enter(sh: Option<&mut CSiftShred>, is_array: bool) -> bool {
    crate::common::global_entry_out(false, || sh.map_or(Ok(false), |sh| sh.enter(is_array)))
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_shred_null(sh: Option<&mut CSiftShred>) {
    crate::common::global_entry(|| sh.map_or(Ok(()), CSiftShred::null));
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_shred_bool(sh: Option<&mut CSiftShred>, b: bool) {
    crate::common::global_entry(|| sh.map_or(Ok(()), |sh| sh.bool_val(b)));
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
pub extern "C" fn sift_shred_finish(sh: Option<&CSiftShred>) {
    crate::common::global_entry(|| sh.map_or(Ok(()), CSiftShred::finish));
}

fn col_shred_create_for_try<'a>(
    mcxt: McxtRef<'a>,
    desc: &sift_abi::PgTupleDesc,
    natts: c_int,
    paths: &CStr,
) -> Result<Option<&'a mut SiftColShredAdapter>, SiftError> {
    let mut bad_key = [0u8; 256];
    // SAFETY: caller guarantees `mcxt`, `desc`, and `paths` are valid; `bad_key` is NUL-terminated on null return.
    unsafe {
        let a = sift_rs_col_shred_create_for(mcxt, desc, natts, paths, &mut bad_key)?;
        if a.is_null() {
            let bk = core::ffi::CStr::from_bytes_until_nul(&bad_key).unwrap_or(c"").to_string_lossy();
            let msg = sift_pg_base::cstr::cstring_lossy(std::format!(
                "the paths option names \"{bk}\", which is not a jsonb column of the index"
            ));
            let hint = c"A path starts with the name of an indexed jsonb column.";
            sift_pg_base::host_result!(sift_r3_raise_err_try(1, msg.as_ptr(), ptr::null(), hint.as_ptr(),))?;
        }
        Ok(a.as_mut())
    }
}

pub fn col_shred_create_try<'a>(
    mcxt: McxtRef<'a>,
    index: &sift_abi::HostRel,
    present: u32,
) -> Result<Option<&'a mut SiftColShredAdapter>, SiftError> {
    // SAFETY: caller guarantees `mcxt` is valid; `index` is a valid open `Relation`.
    unsafe {
        let Some((paths, desc, natts)) = sift_rs_col_shred_index_paths(index) else {
            return Ok(None);
        };
        let dup = cm_pstrdup(sift_pg_base::cstr::c_str(paths))?;
        if dup.is_null() || desc.is_null() {
            return Err(SiftError::invariant("missing shred paths or descriptor"));
        }
        let mut a = col_shred_create_for_try(mcxt, &*desc, natts, sift_pg_base::cstr::c_str(dup))?;
        if let Some(adapter) = a.as_deref_mut() {
            sift_rs_col_shred_add_present(adapter, present);
        }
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
            let paths = if paths.is_null() { c"" } else { CStr::from_ptr(paths) };
            *out = col_shred_create_for_try(McxtRef::from_raw(mcxt), &*desc, natts, paths)?
                .map_or(ptr::null_mut(), ptr::from_mut);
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
        pg_global::result(|| sift_rs_col_shred_row_rc(a, values, isnull, row.cast(), first, &*mcxt, rc.cast()));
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
sift_pg_base::pg_plain_fns! {
    pub sift_r3_arr_iter_end(it: *mut c_void) -> () => {
        if !it.is_null() { sift_pg_sys::pg::array_free_iterator(it.cast()); }
    };
    pub sift_r3_recheck_json_null_cast_raises() -> bool => sift_pg_sys::version::JSON_NULL_CAST_RAISES;
}
sift_pg_base::pg_try_status_fns! {
    pub sift_r3_arr_iter_begin(arr: *const c_void, elem_oid_out: *mut u32, it_out: *mut *mut c_void) => {
        let a = arr.cast_mut().cast::<sift_pg_sys::pg::ArrayType>();
        let elem = (*a).elemtype;
        let mut meta = sift_pg_sys::pg::ArrayMetaState {
            element_type: elem,
            typlen: 0,
            typbyval: false,
            typalign: 0,
            typdelim: 0,
            typioparam: 0,
            typiofunc: 0,
            proc_: sift_pg_sys::pg::FmgrInfo {
                fn_addr: None,
                fn_oid: 0,
                fn_nargs: 0,
                fn_strict: false,
                fn_retset: false,
                fn_stats: 0,
                fn_extra: ptr::null_mut(),
                fn_mcxt: ptr::null_mut(),
                fn_expr: ptr::null_mut(),
            },
        };
        sift_pg_core::sys::crt::shred::sift_rs_shred_arr_elem_meta(elem, true, Some(&mut meta.typlen), Some(&mut meta.typbyval), Some(&mut meta.typalign));
        *elem_oid_out = elem;
        *it_out = sift_pg_sys::pg::array_create_iterator(a, 0, &mut meta).cast();
    };
    pub sift_r3_arr_iter_next(it: *mut c_void, elem_oid: u32, out: *mut CR3ArrElem, has_next_out: *mut bool) => {
        let (mut d, mut nl) = (0usize, false);
        *has_next_out = sift_pg_sys::pg::array_iterate(it.cast(), &mut d, &mut nl);
        if *has_next_out {
            let t = if !nl && !sift_pg_core::sys::crt::shred::sift_rs_shred_arr_is_int(elem_oid) {
                sift_pg_sys::pg::pg_detoast_datum_packed(sift_pg_sys::pg::DatumGetPointer(d))
            } else { ptr::null_mut() };
            let is_int = !nl && t.is_null();
            let ival = if !is_int { 0 } else if elem_oid == sift_abi::pg::INT2OID { i64::from(d as i16) } else if elem_oid == sift_abi::pg::INT4OID { i64::from(d as i32) } else { d as i64 };
            let (str_ptr, str_len) = if t.is_null() { (ptr::null(), 0) } else {
                (sift_pg_sys::pg::VARDATA_ANY(t.cast()).cast(), sift_pg_sys::pg::VARSIZE_ANY_EXHDR(t.cast()) as c_int)
            };
            let str_free_ptr = if !t.is_null() && t.cast::<c_void>() != sift_pg_sys::pg::DatumGetPointer(d) { t.cast() } else { ptr::null_mut() };
            *out = CR3ArrElem { isnull: nl, is_int, ival, str_ptr, str_len, str_free_ptr };
        }
    };
    pub sift_r3_int8_out(v: i64, out: *mut *mut c_char) => *out = sift_pg_sys::pg::DatumGetPointer(sift_pg_sys::pg::DirectFunctionCall1Coll(Some(sift_pg_sys::pg::int8out), 0, v as usize));
    pub sift_r3_recheck_format_type(typid: u32, out: *mut *mut c_char) => *out = sift_pg_sys::pg::format_type_be(typid);
    #[cfg(feature = "testing")]
    pub sift_r3_recheck_init_fmgr(mcxt: *mut HostMemCtx, spec: *const CSiftShredSpec, err_cx_out: *mut *mut HostMemCtx, in_fns_out: *mut *mut c_void) => {
        McxtRef::from_raw(mcxt).switch(|| {
            let sp = &*spec;
            let ncols = sp.ncols.max(0) as usize;
            let fns = sift_pg_sys::pg::palloc0(ncols.max(1) * size_of::<sift_pg_sys::pg::FmgrInfo>()).cast::<sift_pg_sys::pg::FmgrInfo>();
            *err_cx_out = sift_pg_sys::pg::AllocSetContextCreateInternal(
                mcxt.cast(),
                c"sift shred recheck errors".as_ptr(),
                sift_pg_sys::pg::ALLOCSET_SMALL_MINSIZE as usize,
                sift_pg_sys::pg::ALLOCSET_SMALL_INITSIZE as usize,
                sift_pg_sys::pg::ALLOCSET_SMALL_MAXSIZE as usize,
            ).cast();
            for i in 0..ncols {
                let fn_oid = sift_pg_core::sys::crt::shred::sift_rs_shred_recheck_input_fn(c_int::from((*sp.cols.add(i)).ty));
                if fn_oid != 0 {
                    sift_pg_sys::pg::fmgr_info(fn_oid, fns.add(i));
                }
            }
            *in_fns_out = fns.cast();
        });
    };
    pub sift_r3_recheck_input_call_safe(
        in_fns: *mut c_void,
        col: c_int,
        shred_ty: c_int,
        err_cx: *mut HostMemCtx,
        text: *mut c_char,
        ok_out: *mut bool,
        ival_out: *mut i64,
        fval_out: *mut f64,
        edata_out: *mut *mut sift_abi::PgErrorData,
    ) => {
        let mut esc = sift_pg_sys::pg::ErrorSaveContext {
            type_: sift_pg_sys::pg::NodeTag::T_ErrorSaveContext,
            error_occurred: false,
            details_wanted: true,
            error_data: ptr::null_mut(),
        };
        let mut d = 0usize;
        let ok = McxtRef::from_raw(err_cx).switch(|| {
            sift_pg_sys::pg::InputFunctionCallSafe(
                in_fns.cast::<sift_pg_sys::pg::FmgrInfo>().add(col as usize),
                text,
                0,
                -1,
                (&raw mut esc).cast(),
                &mut d,
            )
        });
        sift_pg_sys::pg::pfree(text.cast());
        *ok_out = ok;
        *edata_out = if ok { ptr::null_mut() } else { esc.error_data.cast() };
        if ok {
            match shred_ty {
                crate::shred::abi::SIFT_SHRED_FLOAT4 => *fval_out = f64::from(f32::from_bits(d as u32)),
                crate::shred::abi::SIFT_SHRED_FLOAT8 => *fval_out = f64::from_bits(d as u64),
                crate::shred::abi::SIFT_SHRED_BOOL => *ival_out = i64::from(d != 0),
                crate::shred::abi::SIFT_SHRED_INT2 => *ival_out = i64::from(d as i16),
                crate::shred::abi::SIFT_SHRED_INT4 => *ival_out = i64::from(d as i32),
                _ => *ival_out = d as i64,
            }
        }
    };
    pub sift_r3_recheck_save_error(err_cx: *mut HostMemCtx, code_tag: c_int, msg: *const c_char, edata_out: *mut *mut sift_abi::PgErrorData) => {
        let mut esc = sift_pg_sys::pg::ErrorSaveContext {
            type_: sift_pg_sys::pg::NodeTag::T_ErrorSaveContext,
            error_occurred: false,
            details_wanted: true,
            error_data: ptr::null_mut(),
        };
        McxtRef::from_raw(err_cx).switch(|| {
            if sift_pg_sys::pg::errsave_start((&raw mut esc).cast(), ptr::null()) {
                sift_pg_sys::pg::errcode(sift_pg_core::sys::crt::shred::sift_rs_shred_save_sqlstate(code_tag));
                sift_pg_sys::pg::errmsg_internal(c"%s".as_ptr(), msg);
                sift_pg_sys::pg::errsave_finish((&raw mut esc).cast(), c"jsonb_values.rs".as_ptr(), 0, c"sift_r3_recheck_save_error".as_ptr());
            }
        });
        *edata_out = esc.error_data.cast();
    };
}
