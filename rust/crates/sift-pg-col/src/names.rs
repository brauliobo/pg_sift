use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, cm_rel_info, sift_cpg_arg_cstr, sift_cpg_arg_isnull,
    sift_cpg_arg_oid, sift_cpg_mcxt_current, sift_cpg_rel_kind, sift_cpg_rel_must_exist,
    sift_cpg_rel_name, sift_cpg_table_close, sift_cpg_table_open, sift_r3_proj_quote_ident,
    sift_r3_proj_source_qualname, sift_r3_raise_err_try,
};
use crate::am::tramps::sift_col_rekey;
use crate::host::agg::{
    sift_rs_scope_parse, sift_rs_scope_parsed_col, sift_rs_scope_parsed_drop,
    sift_rs_scope_parsed_get, sift_rs_scope_parsed_len,
};
use crate::host::f1::{sift_conn_parse, sift_conn_specs_free};
use crate::host::f2_store::sift_rs_shred_spec_parse;
use crate::host::sys::{
    sift_names_list_option, sift_rs_names_before_clear, sift_rs_names_is_following,
    sift_rs_names_rewrite_option_for_am, sift_rs_names_set_following, sift_rs_names_splice_expr,
};
use crate::host::types::SiftNameChange;
use crate::host::types::agg::{SiftRsScopeRelView, SiftRsScopeSpecView};
use crate::ks::sift_keystore_follow_names;
use crate::leaves::access;
use crate::names_driver::{sift_rs_col_names_before, sift_rs_col_names_follow_ddl};
use crate::pg_prim::{
    sift_cpg_arg_i32, sift_cpg_check_interrupts, sift_cpg_ereport_msg, sift_cpg_mcxt_create,
    sift_cpg_mcxt_switch,
};
use crate::pg_rs_call_out;
use crate::scope::declaration::NOTICE_ELEVEL;
use crate::suggest_walk::sift_rs_suggest_walk_doc;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftColSample;
use sift_abi::pg::JSONBOID;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_core::sys::crt::col_names_orch::{
    CConnItem, CListLookupItem, CScopeItem, CScopeRel, SiftRsNamesRewriteConnectArgs,
    SiftRsNamesRewriteListLookupArgs, SiftRsNamesRewritePairsArgs, sift_rs_names_rewrite_connect,
    sift_rs_names_rewrite_list_lookup, sift_rs_names_rewrite_pairs, sift_rs_names_rewrite_scope,
};
use sift_pg_core::sys::root::col::suggest::{
    sift_rs_suggest_docs, sift_rs_suggest_emit, sift_rs_suggest_free, sift_rs_suggest_new,
};
use std::ffi::CString;
use std::format;
use std::vec::Vec;
unsafe fn cstr_lossy(p: *const c_char) -> std::borrow::Cow<'static, str> {
    if p.is_null() {
        std::borrow::Cow::Borrowed("")
    } else {
        unsafe { CStr::from_ptr(p) }.to_string_lossy()
    }
}
pub unsafe fn sift_flip7_quote_identifier(ident: *const c_char) -> *const c_char {
    let mut out = ident;
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { sift_r3_proj_quote_ident(ident, &mut out, &mut eb) };
    out
}
unsafe fn names_quote_quiet(ident: *const c_char) -> *const c_char {
    unsafe { sift_flip7_quote_identifier(ident) }
}
unsafe fn names_resolve_quiet(host: u32, schema: *const c_char, name: *const c_char) -> u32 {
    unsafe {
        crate::common::resolve_scope_rel(
            host,
            schema,
            name,
            NO_LOCK,
            true,
            &mut SiftErrBuf::default(),
        )
    }
    .unwrap_or(0)
}
unsafe fn names_opt_quiet(
    opt: *const c_char,
    text: *const c_char,
    from: *const c_char,
    to: *const c_char,
) -> *const c_char {
    unsafe { sift_names_list_option(opt, text, from, to) }
}
unsafe fn names_expr_quiet(
    text: *const c_char,
    from: *const c_char,
    to: *const c_char,
) -> *const c_char {
    let mut out = text as *mut c_char;
    let mut eb = SiftErrBuf::default();
    if unsafe { rewrite_expr_try(text, from, to, &mut out, &mut eb) } == SiftStatus::Ok {
        out
    } else {
        text
    }
}
fn host_ns_name(host: u32) -> *const c_char {
    let mut c_res = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    if unsafe { access::sift_cm_names_namespace(host as u64, &mut c_res, &mut eb) }
        == SiftStatus::Ok
    {
        c_res.cast()
    } else {
        c"".as_ptr()
    }
}
pub unsafe fn sift_flip7_names_connect_text(
    text: *const c_char,
    host: u32,
    chg: *const SiftNameChange,
) -> *mut c_char {
    let mut err = ptr::null();
    let all = unsafe { sift_conn_parse(text, &mut err) };
    if all.is_null() {
        return ptr::null_mut();
    }
    let n = unsafe { (*all).n } as usize;
    let mut items = Vec::with_capacity(n);
    for i in 0..n {
        let s = unsafe { &*(*all).c[i] };
        items.push(CConnItem {
            fk: s.fk,
            parent_schema: s.parent_schema,
            parent_table: s.parent_table,
            parent_key: s.parent_key,
        });
    }
    let ns = host_ns_name(host);
    let res = unsafe {
        sift_rs_names_rewrite_connect(SiftRsNamesRewriteConnectArgs {
            mcxt: sift_cpg_mcxt_current(),
            automatic: (*all).automatic,
            items: &items[..n],
            host,
            now_schema: ns,
            c: chg.cast(),
            resolve_cb: names_resolve_quiet,
            quote_cb: names_quote_quiet,
        })
    };
    unsafe { sift_conn_specs_free(all) };
    res
}
fn conv_scope_rel(r: SiftRsScopeRelView) -> CScopeRel {
    CScopeRel {
        schema: r.schema,
        name: r.name,
        a: r.a,
        b: r.b,
        index_name: r.index_name,
    }
}
pub unsafe fn sift_flip7_names_scope_text(
    text: *const c_char,
    host: u32,
    chg: *const SiftNameChange,
) -> *mut c_char {
    unsafe {
        let mut parsed = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        if sift_rs_scope_parse(text, &mut parsed, &mut eb) != SiftStatus::Ok || parsed.is_null() {
            return ptr::null_mut();
        }
        let n = sift_rs_scope_parsed_len(parsed) as usize;
        let mut col_vecs: Vec<Vec<*const c_char>> = Vec::with_capacity(n);
        let mut items: Vec<CScopeItem> = Vec::with_capacity(n);
        for i in 0..n {
            let mut sv = core::mem::MaybeUninit::<SiftRsScopeSpecView>::zeroed().assume_init();
            if !sift_rs_scope_parsed_get(parsed, i as c_int, &mut sv) {
                continue;
            }
            let nc = sv.ncols as usize;
            let mut cs = Vec::with_capacity(nc);
            for k in 0..nc {
                cs.push(sift_rs_scope_parsed_col(parsed, i as c_int, k as u32));
            }
            let cols_ptr = if cs.is_empty() {
                ptr::null()
            } else {
                cs.as_ptr()
            };
            col_vecs.push(cs);
            items.push(CScopeItem {
                key_name: sv.key_name,
                fk: sv.fk,
                rel: conv_scope_rel(sv.rel),
                has_joined: sv.has_joined,
                joined: conv_scope_rel(sv.joined),
                via: conv_scope_rel(sv.via),
                cols: cols_ptr,
                ncols: sv.ncols as c_int,
                max_multiplicity: sv.max_multiplicity,
            });
        }
        let ns = host_ns_name(host);
        let res = sift_rs_names_rewrite_scope(
            sift_cpg_mcxt_current(),
            &items[..n],
            host,
            ns,
            chg.cast(),
            names_resolve_quiet,
            names_quote_quiet,
        );
        sift_rs_scope_parsed_drop(parsed.cast());
        res
    }
}
pub unsafe fn sift_flip7_names_pairs_text(
    text: *const c_char,
    host: u32,
    chg: *const SiftNameChange,
) -> *mut c_char {
    unsafe {
        let wrapped = CString::new(format!("_scope: member -> {}", cstr_lossy(text))).unwrap();
        let mut parsed = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        if sift_rs_scope_parse(wrapped.as_ptr(), &mut parsed, &mut eb) != SiftStatus::Ok
            || parsed.is_null()
            || sift_rs_scope_parsed_len(parsed) != 1
        {
            if !parsed.is_null() {
                sift_rs_scope_parsed_drop(parsed.cast());
            }
            return ptr::null_mut();
        }
        let mut sv = core::mem::MaybeUninit::<SiftRsScopeSpecView>::zeroed().assume_init();
        sift_rs_scope_parsed_get(parsed, 0, &mut sv);
        let r = conv_scope_rel(sv.rel);
        let j = conv_scope_rel(sv.joined);
        let v = conv_scope_rel(sv.via);
        let ns = host_ns_name(host);
        let res = sift_rs_names_rewrite_pairs(SiftRsNamesRewritePairsArgs {
            mcxt: sift_cpg_mcxt_current(),
            rel: &r,
            has_joined: sv.has_joined,
            joined: &j,
            via: &v,
            host,
            now_schema: ns,
            c: chg.cast(),
            resolve_cb: names_resolve_quiet,
            quote_cb: names_quote_quiet,
        });
        sift_rs_scope_parsed_drop(parsed.cast());
        res
    }
}
pub unsafe fn sift_flip7_names_list_lookup_text(
    text: *const c_char,
    host: u32,
    chg: *const SiftNameChange,
) -> *mut c_char {
    let mut it = CListLookupItem::default();
    let mut eb = SiftErrBuf::default();
    if unsafe {
        access::sift_cm_names_lookup_list((text as *mut u8).cast(), (&raw mut it).cast(), &mut eb)
    } != SiftStatus::Ok
    {
        return ptr::null_mut();
    }
    let ns = host_ns_name(host);
    unsafe {
        sift_rs_names_rewrite_list_lookup(SiftRsNamesRewriteListLookupArgs {
            mcxt: sift_cpg_mcxt_current(),
            item: &raw const it,
            host,
            now_schema: ns,
            c: chg.cast(),
            resolve_cb: names_resolve_quiet,
            quote_cb: names_quote_quiet,
            opt_cb: names_opt_quiet,
            expr_cb: names_expr_quiet,
        })
    }
}
pub unsafe fn sift_flip7_names_renamed_options_walk(
    index: *mut HostRel,
    chg: *const SiftNameChange,
) -> *mut sift_abi::PgList {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let info = cm_rel_info(index);
        let host = info.heap_oid;
        let mut ac_res = ptr::null_mut();
        if access::sift_cm_names_am_name(u64::from(info.am), &mut ac_res, &mut eb) != SiftStatus::Ok
        {
            return ptr::null_mut();
        }
        let amname: *const c_char = ac_res.cast();
        let mut rc_b0: bool = false;
        let mut rc_u0: u64 = 0;
        if access::sift_cm_relation_options(index.cast(), &mut rc_b0, &mut rc_u0, &mut eb)
            != SiftStatus::Ok
            || rc_b0
        {
            return ptr::null_mut();
        }
        let mut uc_i1: i64 = 0;
        let mut uc_p0 = ptr::null_mut();
        if access::sift_cm_option_pairs(rc_u0, &mut uc_p0, &mut uc_i1, &mut eb) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let pairs = uc_p0.cast::<crate::host::types::CDefPair>();
        let n = uc_i1 as usize;
        let mut out_list: *mut c_void = ptr::null_mut();
        for p in sift_pg_base::guard::opt_slice(pairs, n) {
            if p.val.is_null() {
                continue;
            }
            let text = sift_rs_names_rewrite_option_for_am(p.name, amname, p.val, host, chg);
            if !text.is_null() {
                let mut lc_res = out_list;
                if access::sift_cm_names_append_option(
                    p.name.cast_mut().cast(),
                    text.cast(),
                    &mut lc_res,
                    &mut eb,
                ) != SiftStatus::Ok
                {
                    return ptr::null_mut();
                }
                out_list = lc_res;
            }
        }
        out_list.cast()
    }
}
pub unsafe fn rewrite_expr_try(
    text: *const c_char,
    from: *const c_char,
    to: *const c_char,
    out: *mut *mut c_char,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let mut c_i0: i64 = 0;
    let mut c_p2 = ptr::null_mut();
    let mut c_p3 = ptr::null_mut();
    crate::try_status!(unsafe {
        access::sift_cm_names_expression_refs(
            (from as *mut u8).cast(),
            (text as *mut u8).cast(),
            &mut c_p2,
            &mut c_p3,
            &mut c_i0,
            eb,
        )
    });
    unsafe {
        *out = sift_rs_names_splice_expr(
            c_p2.cast(),
            7, // strlen("SELECT ")
            c_p3.cast(),
            c_i0 as c_int,
            to,
        );
    }
    SiftStatus::Ok
}
pub unsafe extern "C" fn sift_names_rewrite_expr(
    text: *const c_char,
    from: *const c_char,
    to: *const c_char,
) -> *mut c_char {
    unsafe {
        pg_global::call_out(ptr::null_mut(), |out, eb| {
            rewrite_expr_try(text, from, to, out, eb)
        })
    }
}
#[derive(Debug)]
pub struct SuggestSpecTryArgs<'a0> {
    pub rel: *mut HostRel,
    pub attno: i16,
    pub col: *const c_char,
    pub count: c_int,
    pub ncols: *mut c_int,
    pub ngroups: *mut c_int,
    pub sample: *const c_void,
    pub out: *mut *mut c_char,
    pub eb: &'a0 mut SiftErrBuf,
}
pub unsafe fn suggest_spec_try(
    SuggestSpecTryArgs {
        rel,
        attno,
        col,
        count,
        ncols,
        ngroups,
        sample,
        out,
        eb,
    }: SuggestSpecTryArgs<'_>,
) -> SiftStatus {
    let tree = sift_rs_suggest_new(unsafe { *ncols }, unsafe { *ngroups });
    let st = unsafe {
        access::sift_cm_names_sample(
            rel.cast(),
            (sample as *mut u8).cast(),
            tree.cast(),
            (sift_rs_suggest_walk_doc as *mut u8).cast(),
            (sift_rs_suggest_docs as *mut u8).cast(),
            attno as i64,
            count as i64,
            eb,
        )
    };
    let mut result = ptr::null_mut();
    let mut final_st = st;
    if final_st == SiftStatus::Ok {
        result = unsafe { sift_rs_suggest_emit(&mut *tree, col, ncols, ngroups) };
        if !result.is_null() {
            let mut spec = ptr::null_mut();
            final_st = unsafe { sift_rs_shred_spec_parse(result, false, &mut spec, eb) };
        }
    }
    unsafe { sift_rs_suggest_free(tree) };
    if final_st == SiftStatus::Ok {
        unsafe { *out = result };
    }
    let _ = (
        sift_cpg_check_interrupts,
        sift_cpg_mcxt_create,
        sift_cpg_mcxt_switch,
        sift_keystore_follow_names,
    );
    final_st
}
pub unsafe extern "C" fn sift_col_suggest_spec(
    rel: *mut HostRel,
    attno: i16,
    col: *const c_char,
    count: c_int,
    ncols: *mut c_int,
    ngroups: *mut c_int,
    sample: *const SiftColSample,
) -> *mut c_char {
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            suggest_spec_try(SuggestSpecTryArgs {
                rel,
                attno,
                col,
                count,
                ncols,
                ngroups,
                sample: sample.cast(),
                out,
                eb,
            })
        })
    }
}
unsafe fn require_names_args(
    fcinfo: *mut sift_abi::HostCallInfo,
    function: &str,
    args: &[(i32, &str)],
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    for &(i, name) in args {
        if unsafe { sift_cpg_arg_isnull(fcinfo, i) } {
            let msg =
                CString::new(format!("{function}: the argument {name} must not be NULL")).unwrap();
            return unsafe {
                sift_r3_raise_err_try(20, msg.as_ptr(), ptr::null(), ptr::null(), eb)
            };
        }
    }
    SiftStatus::Ok
}
pub unsafe fn names_sql_dispatch(
    id: i32,
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut usize,
    isnull: *mut bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        match id {
            40 => {
                *isnull = true;
                crate::guard::run_ffi(eb, || sift_rs_col_names_before(fcinfo))
            }
            41 => {
                *out = sift_rs_names_is_following() as usize;
                SiftStatus::Ok
            }
            42 => {
                *isnull = true;
                let trigger_info = access::sift_cm_trigger_info(fcinfo.cast());
                if !trigger_info.event_trigger {
                    return sift_r3_raise_err_try(
                        7,
                        c"not fired by the event trigger manager".as_ptr(),
                        ptr::null(),
                        ptr::null(),
                        eb,
                    );
                }
                let stmt = trigger_info.statement;
                access::sift_cm_names_check_rename(
                    stmt,
                    (sift_rs_names_set_following as *mut u8).cast(),
                    (sift_rs_col_names_follow_ddl as *mut u8).cast(),
                    (sift_rs_names_before_clear as *mut u8).cast(),
                    eb,
                )
            }
            43 | 44 => {
                if sift_cpg_arg_isnull(fcinfo, 0) {
                    *isnull = true;
                    return SiftStatus::Ok;
                }
                let fn_nm = if id == 43 {
                    "sift._names_expr"
                } else {
                    "sift._names_exprs"
                };
                crate::try_status!(require_names_args(
                    fcinfo,
                    fn_nm,
                    &[(1, "from_name"), (2, "to_name")],
                    eb
                ));
                let (mut from, mut to) = (ptr::null_mut(), ptr::null_mut());
                crate::try_status!(sift_cpg_arg_cstr(fcinfo, 1, &mut from, eb));
                crate::try_status!(sift_cpg_arg_cstr(fcinfo, 2, &mut to, eb));
                if id == 43 {
                    let mut s0 = ptr::null_mut();
                    crate::try_status!(sift_cpg_arg_cstr(fcinfo, 0, &mut s0, eb));
                    let mut res = ptr::null_mut();
                    crate::try_status!(rewrite_expr_try(s0, from, to, &mut res, eb));
                    return crate::pg_prim::cstr_to_text_z(res, out, eb);
                }
                let mut c_res: u64 = 0;
                let st = access::sift_cm_names_parse_options(
                    fcinfo.cast(),
                    from.cast(),
                    to.cast(),
                    &mut c_res,
                    eb,
                );
                if st == SiftStatus::Ok {
                    *out = c_res as usize;
                }
                st
            }
            45 => {
                if sift_cpg_arg_isnull(fcinfo, 1) {
                    *isnull = true;
                    return SiftStatus::Ok;
                }
                crate::try_status!(require_names_args(
                    fcinfo,
                    "sift._names_option",
                    &[(0, "option"), (2, "from_name"), (3, "to_name")],
                    eb,
                ));
                let (mut opt, mut val, mut from, mut to) = (
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                for (i, dst) in [(0, &mut opt), (1, &mut val), (2, &mut from), (3, &mut to)] {
                    crate::try_status!(sift_cpg_arg_cstr(fcinfo, i, dst, eb));
                }
                let written = sift_names_list_option(opt, val, from, to);
                let res = if !written.is_null() { written } else { val };
                crate::pg_prim::cstr_to_text_z(res, out, eb)
            }
            46 => {
                crate::try_status!(require_names_args(
                    fcinfo,
                    "sift.suggest_paths",
                    &[(0, "rel"), (1, "column_name")],
                    eb,
                ));
                let sample = if sift_cpg_arg_isnull(fcinfo, 2) {
                    2000
                } else {
                    sift_cpg_arg_i32(fcinfo, 2)
                };
                let mut relid = 0u32;
                let st = sift_cpg_rel_must_exist(sift_cpg_arg_oid(fcinfo, 0), &mut relid, eb);
                sift_pg_base::try_status!(st);
                let mut col = ptr::null_mut();
                crate::try_status!(sift_cpg_arg_cstr(fcinfo, 1, &mut col, eb));
                if !(1..=100_000).contains(&sample) {
                    return sift_r3_raise_err_try(
                        1,
                        c"sample must be between 1 and 100000".as_ptr(),
                        ptr::null(),
                        ptr::null(),
                        eb,
                    );
                }
                let mut rel = ptr::null_mut();
                crate::try_status!(sift_cpg_table_open(relid, ACCESS_SHARE_LOCK, &mut rel, eb));
                let rk = sift_cpg_rel_kind(rel) as u8;
                if rk != b'r' && rk != b'm' {
                    let rn = cstr_lossy(sift_cpg_rel_name(rel));
                    let msg = CString::new(format!("\"{rn}\" is not a table")).unwrap();
                    sift_cpg_table_close(rel, ACCESS_SHARE_LOCK);
                    return sift_r3_raise_err_try(8, msg.as_ptr(), ptr::null(), ptr::null(), eb);
                }
                let mut ac_b0: bool = false;
                let mut ac_i0: i64 = 0;
                let mut ac_u0: u64 = 0;
                let st = access::sift_cm_names_suggest_info(
                    rel.cast(),
                    col.cast(),
                    &mut ac_i0,
                    &mut ac_u0,
                    &mut ac_b0,
                    eb,
                );
                if st != SiftStatus::Ok {
                    sift_cpg_table_close(rel, ACCESS_SHARE_LOCK);
                    return st;
                }
                let attno = ac_i0 as i16;
                if attno == 0 {
                    let cs = cstr_lossy(col);
                    let msg = CString::new(format!("column \"{cs}\" does not exist")).unwrap();
                    sift_cpg_table_close(rel, ACCESS_SHARE_LOCK);
                    return sift_r3_raise_err_try(5, msg.as_ptr(), ptr::null(), ptr::null(), eb);
                }
                if ac_u0 as u32 != JSONBOID {
                    let cs = cstr_lossy(col);
                    let msg = CString::new(format!("column \"{cs}\" is not jsonb")).unwrap();
                    sift_cpg_table_close(rel, ACCESS_SHARE_LOCK);
                    return sift_r3_raise_err_try(14, msg.as_ptr(), ptr::null(), ptr::null(), eb);
                }
                if ac_b0 {
                    let cs = cstr_lossy(col);
                    let msg = CString::new(format!(
                        "column \"{cs}\" is a virtual generated column: no row stores its documents"
                    ))
                    .unwrap();
                    let hint = c"Ask for the paths of the column it is computed from.";
                    sift_cpg_table_close(rel, ACCESS_SHARE_LOCK);
                    return sift_r3_raise_err_try(2, msg.as_ptr(), ptr::null(), hint.as_ptr(), eb);
                }
                let (mut ncols, mut ngroups) = (0, 0);
                let mut res = ptr::null_mut();
                let st = suggest_spec_try(SuggestSpecTryArgs {
                    rel,
                    attno,
                    col,
                    count: sample,
                    ncols: &mut ncols,
                    ngroups: &mut ngroups,
                    sample: ptr::null(),
                    out: &mut res,
                    eb,
                });
                sift_cpg_table_close(rel, ACCESS_SHARE_LOCK);
                sift_pg_base::try_status!(st);
                if res.is_null() {
                    *isnull = true;
                    return SiftStatus::Ok;
                }
                crate::pg_prim::cstr_to_text_z(res, out, eb)
            }
            _ => SiftStatus::ErrInvalidParam,
        }
    }
}
pub(crate) unsafe fn sift_cm_names_rekey_attribute(
    index2: *mut c_void,
    pos: i64,
    ch: *mut c_void,
    p2: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let idx = index2;
        let mut rekeyed = false;
        let st = crate::guard::run_ffi(eb, || {
            crate::host::table::sift_rs_col_rekey(
                idx.cast(),
                pos as c_int,
                ch.cast(),
                p2.cast(),
                &mut rekeyed,
            )
        });
        if st != SiftStatus::Ok || rekeyed {
            return st;
        }
        let mut qname = ptr::null_mut();
        crate::try_status!(sift_r3_proj_source_qualname(
            crate::am::relation_access::sift_cpg_rel_oid(idx.cast()),
            &mut qname,
            &mut *eb,
        ));
        let (iname, from, to, qn) = (
            cstr_lossy(sift_cpg_rel_name(idx.cast())),
            cstr_lossy(ch.cast()),
            cstr_lossy(p2.cast()),
            cstr_lossy(qname),
        );
        let msg = CString::new(format!(
                "sift_col index \"{iname}\": its segments cannot follow the rename of column \"{from}\" to \"{to}\""
            ))
            .unwrap();
        let det = c"They do not hold the leaves the index names now, so it stays stale: reads refuse it until it is built again.";
        let hint = CString::new(format!(
                "CREATE INDEX CONCURRENTLY a new index like this one, then DROP INDEX {qn}: no scan is lost."
            ))
            .unwrap();
        let _ = sift_col_rekey;
        sift_cpg_ereport_msg(NOTICE_ELEVEL, msg.as_ptr(), det.as_ptr(), hint.as_ptr(), eb)
    }
}
