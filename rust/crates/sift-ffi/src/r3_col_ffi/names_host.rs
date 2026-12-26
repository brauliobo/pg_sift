//! Host bridge, SQL handlers, and C-caller trampolines for col name tracking and
//! `suggest_paths` (replaces `src/host_pg/col_names.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use std::ffi::CString;
use std::format;
use std::vec::Vec;

use crate::agg_plan_ffi::scope::{
    SiftRsScopeRelView, SiftRsScopeSpecView, sift_rs_scope_parse, sift_rs_scope_parsed_col,
    sift_rs_scope_parsed_drop, sift_rs_scope_parsed_get, sift_rs_scope_parsed_len,
};
use crate::flip3_f2_storage::shred_spec_ffi::sift_rs_shred_spec_parse;
use crate::flip7_core_root::col_names::{
    sift_rs_names_before_clear, sift_rs_names_is_following, sift_rs_names_set_following,
    sift_rs_names_splice_expr,
};
use crate::flip7_core_root::col_names_text::{
    SiftNameChange, sift_names_list_option, sift_rs_names_rewrite_option_for_am,
};
use crate::flip7_core_root::col_suggest::{
    SuggestTree, sift_rs_suggest_docs, sift_rs_suggest_emit, sift_rs_suggest_free,
    sift_rs_suggest_new,
};
use crate::r3_col_ffi::am_host_a::{
    ACCESS_SHARE_LOCK, NO_LOCK, cm_op, cm_q, cm_rel_info, sift_cpg_arg_cstr, sift_cpg_arg_isnull,
    sift_cpg_arg_oid, sift_cpg_cstr_to_text, sift_cpg_get_attnum, sift_cpg_index_close,
    sift_cpg_index_open, sift_cpg_mcxt_current, sift_cpg_rel_kind, sift_cpg_rel_must_exist,
    sift_cpg_rel_name, sift_cpg_table_close, sift_cpg_table_open, sift_r3_proj_quote_ident,
    sift_r3_proj_source_qualname, sift_r3_raise_err_try,
};
use crate::r3_col_ffi::am_tramps::{sift_col_am_oid, sift_col_rekey};
use crate::r3_col_ffi::col_names_driver::{sift_rs_col_names_before, sift_rs_col_names_follow_ddl};
use crate::r3_col_ffi::ks_host::{ks_cat_act, sift_keystore_follow_names};
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_arg_i32, sift_cpg_check_interrupts, sift_cpg_ereport_msg,
    sift_cpg_mcxt_create, sift_cpg_mcxt_switch,
};
use crate::r3_col_ffi::suggest_walk::sift_rs_suggest_walk_doc;
use crate::r3_core_ffi::col_names_orch_ffi::{
    CConnItem, CListLookupItem, CScopeItem, CScopeRel, sift_rs_names_rewrite_connect,
    sift_rs_names_rewrite_list_lookup, sift_rs_names_rewrite_pairs, sift_rs_names_rewrite_scope,
};
use crate::r3_f1_bm_ffi::conn::decl::{sift_conn_parse, sift_conn_specs_free};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

use crate::r3_col_ffi::scope_host_a::NOTICE_ELEVEL;
use sift_abi::pg::JSONBOID;

unsafe extern "C" {
    fn sift_cm_names_op(op: i32, c: *mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus;
}

#[inline]
unsafe fn nm_op(op: i32, c: &mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_cm_names_op(op, c, err) }
}

unsafe fn cstr_lossy(p: *const c_char) -> std::borrow::Cow<'static, str> {
    if p.is_null() {
        std::borrow::Cow::Borrowed("")
    } else {
        unsafe { CStr::from_ptr(p) }.to_string_lossy()
    }
}

// ---- flip7_core_root/col_names*.rs host wrappers ----

pub(crate) unsafe fn sift_flip7_quote_identifier(ident: *const c_char) -> *const c_char {
    let mut out = ident;
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { sift_r3_proj_quote_ident(ident, &mut out, &mut eb) };
    out
}

unsafe extern "C" fn names_quote_quiet(ident: *const c_char) -> *const c_char {
    unsafe { sift_flip7_quote_identifier(ident) }
}

unsafe extern "C" fn names_resolve_quiet(
    host: u32,
    schema: *const c_char,
    name: *const c_char,
) -> u32 {
    let mut c = CpgCall::default()
        .i(0, 18)
        .u(0, host as u64)
        .p(0, schema as *mut c_void)
        .p(1, name as *mut c_void)
        .i(1, NO_LOCK as i64)
        .b(0, true);
    let mut eb = SiftErrBuf::default();
    if unsafe { cm_op(12, &mut c, &mut eb) } == SiftStatus::Ok {
        c.u[1] as u32
    } else {
        0
    }
}

unsafe extern "C" fn names_opt_quiet(
    opt: *const c_char,
    text: *const c_char,
    from: *const c_char,
    to: *const c_char,
) -> *const c_char {
    unsafe { sift_names_list_option(opt, text, from, to) }
}

unsafe extern "C" fn names_expr_quiet(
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

unsafe fn host_ns_name(host: u32) -> *const c_char {
    let mut c = CpgCall::default().i(0, 0).u(0, host as u64);
    let mut eb = SiftErrBuf::default();
    if unsafe { nm_op(1, &mut c, &mut eb) } == SiftStatus::Ok {
        c.p[0].cast()
    } else {
        c"".as_ptr()
    }
}

pub(crate) unsafe fn sift_flip7_names_connect_text(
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
    let ns = unsafe { host_ns_name(host) };
    let res = unsafe {
        sift_rs_names_rewrite_connect(
            sift_cpg_mcxt_current().cast(),
            (*all).automatic,
            items.as_ptr(),
            n as c_int,
            host,
            ns,
            chg.cast(),
            names_resolve_quiet,
            names_quote_quiet,
        )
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

pub(crate) unsafe fn sift_flip7_names_scope_text(
    text: *const c_char,
    host: u32,
    chg: *const SiftNameChange,
) -> *mut c_char {
    let mut parsed = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    if unsafe { sift_rs_scope_parse(text, &mut parsed, &mut eb) } != SiftStatus::Ok
        || parsed.is_null()
    {
        return ptr::null_mut();
    }
    let n = unsafe { sift_rs_scope_parsed_len(parsed) } as usize;
    let mut col_vecs: Vec<Vec<*const c_char>> = Vec::with_capacity(n);
    let mut items: Vec<CScopeItem> = Vec::with_capacity(n);
    for i in 0..n {
        let mut sv =
            unsafe { core::mem::MaybeUninit::<SiftRsScopeSpecView>::zeroed().assume_init() };
        if !unsafe { sift_rs_scope_parsed_get(parsed, i as c_int, &mut sv) } {
            continue;
        }
        let nc = sv.ncols as usize;
        let mut cs = Vec::with_capacity(nc);
        for k in 0..nc {
            cs.push(unsafe { sift_rs_scope_parsed_col(parsed, i as c_int, k as u32) });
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
    let ns = unsafe { host_ns_name(host) };
    let res = unsafe {
        sift_rs_names_rewrite_scope(
            sift_cpg_mcxt_current().cast(),
            items.as_ptr(),
            n as c_int,
            host,
            ns,
            chg.cast(),
            names_resolve_quiet,
            names_quote_quiet,
        )
    };
    unsafe { sift_rs_scope_parsed_drop(parsed.cast()) };
    res
}

pub(crate) unsafe fn sift_flip7_names_pairs_text(
    text: *const c_char,
    host: u32,
    chg: *const SiftNameChange,
) -> *mut c_char {
    let wrapped =
        CString::new(format!("_scope: member -> {}", unsafe { cstr_lossy(text) })).unwrap();
    let mut parsed = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    if unsafe { sift_rs_scope_parse(wrapped.as_ptr(), &mut parsed, &mut eb) } != SiftStatus::Ok
        || parsed.is_null()
        || unsafe { sift_rs_scope_parsed_len(parsed) } != 1
    {
        if !parsed.is_null() {
            unsafe { sift_rs_scope_parsed_drop(parsed.cast()) };
        }
        return ptr::null_mut();
    }
    let mut sv = unsafe { core::mem::MaybeUninit::<SiftRsScopeSpecView>::zeroed().assume_init() };
    unsafe { sift_rs_scope_parsed_get(parsed, 0, &mut sv) };
    let r = conv_scope_rel(sv.rel);
    let j = conv_scope_rel(sv.joined);
    let v = conv_scope_rel(sv.via);
    let ns = unsafe { host_ns_name(host) };
    let res = unsafe {
        sift_rs_names_rewrite_pairs(
            sift_cpg_mcxt_current().cast(),
            &r,
            sv.has_joined,
            &j,
            &v,
            host,
            ns,
            chg.cast(),
            names_resolve_quiet,
            names_quote_quiet,
        )
    };
    unsafe { sift_rs_scope_parsed_drop(parsed.cast()) };
    res
}

pub(crate) unsafe fn sift_flip7_names_list_lookup_text(
    text: *const c_char,
    host: u32,
    chg: *const SiftNameChange,
) -> *mut c_char {
    let mut it = core::mem::MaybeUninit::<CListLookupItem>::zeroed();
    let mut c = CpgCall::default()
        .i(0, 1)
        .p(0, text as *mut c_void)
        .p(1, it.as_mut_ptr().cast());
    let mut eb = SiftErrBuf::default();
    if unsafe { nm_op(1, &mut c, &mut eb) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let ns = unsafe { host_ns_name(host) };
    unsafe {
        sift_rs_names_rewrite_list_lookup(
            sift_cpg_mcxt_current().cast(),
            it.as_ptr(),
            host,
            ns,
            chg.cast(),
            names_resolve_quiet,
            names_quote_quiet,
            names_opt_quiet,
            names_expr_quiet,
        )
    }
}

pub(crate) unsafe fn sift_flip7_names_renamed_options_walk(
    index: *mut c_void,
    chg: *const SiftNameChange,
) -> *mut c_void {
    let mut eb = SiftErrBuf::default();
    let info = unsafe { cm_rel_info(index) };
    let host = info.u[1] as u32;
    let mut ac = CpgCall::default().i(0, 2).u(0, info.u[0]);
    if unsafe { nm_op(1, &mut ac, &mut eb) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let amname: *const c_char = ac.p[0].cast();
    let mut rc = CpgCall::default().i(0, 5).p(0, index);
    if unsafe { cm_op(15, &mut rc, &mut eb) } != SiftStatus::Ok || rc.b[0] {
        return ptr::null_mut();
    }
    let mut uc = CpgCall::default().i(0, 4).u(0, rc.u[0]);
    if unsafe { cm_op(15, &mut uc, &mut eb) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let pairs = uc.p[0].cast::<crate::r3_tbl2_ffi::col_am_options::CDefPair>();
    let n = uc.i[1] as usize;
    let mut out_list: *mut c_void = ptr::null_mut();
    for i in 0..n {
        let p = unsafe { &*pairs.add(i) };
        if p.val.is_null() {
            continue;
        }
        let text = unsafe { sift_rs_names_rewrite_option_for_am(p.name, amname, p.val, host, chg) };
        if !text.is_null() {
            let mut lc = CpgCall::default()
                .i(0, 3)
                .p(0, out_list)
                .p(1, p.name.cast_mut().cast())
                .p(2, text.cast());
            if unsafe { nm_op(1, &mut lc, &mut eb) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            out_list = lc.p[0];
        }
    }
    out_list
}

// ---- sift_cpg_names_op in Rust (replaces col_names.c switch) ----

pub(crate) unsafe extern "C" fn sift_cpg_names_op(
    op: i32,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let c = unsafe { &mut *c };
    match op {
        12 if c.i[0] == 1 => {
            c.i[1] = unsafe { sift_cpg_get_attnum(c.u[0] as u32, c.p[0].cast()) } as i64;
            SiftStatus::Ok
        }
        13 => match c.i[0] {
            0 => {
                let mut r = ptr::null_mut();
                let st = unsafe { sift_cpg_table_open(c.u[0] as u32, c.i[1] as c_int, &mut r, eb) };
                if st == SiftStatus::Ok {
                    c.p[0] = r;
                }
                st
            }
            1 => {
                unsafe { sift_cpg_table_close(c.p[0], c.i[1] as c_int) };
                SiftStatus::Ok
            }
            2 => {
                let mut r = ptr::null_mut();
                let st = unsafe { sift_cpg_index_open(c.u[0] as u32, c.i[1] as c_int, &mut r, eb) };
                if st == SiftStatus::Ok {
                    c.p[0] = r;
                }
                st
            }
            3 => {
                unsafe { sift_cpg_index_close(c.p[0], c.i[1] as c_int) };
                SiftStatus::Ok
            }
            _ => unsafe { ks_cat_act(5, 0, 0, 0, ptr::null(), eb) },
        },
        14 => match c.i[0] {
            0 => {
                let mut lc = CpgCall::default().i(0, 7).p(0, c.p[0]);
                let st = unsafe { cm_op(13, &mut lc, eb) };
                if st == SiftStatus::Ok {
                    c.u[0] = unsafe { sift_col_am_oid() } as u64;
                    c.p[1] = lc.p[1];
                    c.i[1] = lc.i[1];
                }
                st
            }
            1 => {
                let mut amc = CpgCall::default().i(0, 11).u(0, c.u[0]);
                let st = unsafe { cm_op(17, &mut amc, eb) };
                if st == SiftStatus::Ok {
                    c.u[1] = amc.u[1];
                    c.b[0] = amc.b[0];
                }
                st
            }
            2 => {
                c.b[0] = unsafe { sift_cpg_rel_kind(c.p[0]) } as u8 == b'i';
                SiftStatus::Ok
            }
            _ => {
                let info = unsafe { cm_rel_info(c.p[0]) };
                let mut amc = CpgCall::default().i(0, 11).u(0, unsafe {
                    crate::r3_col_ffi::am_host_a::sift_cpg_rel_oid(c.p[0])
                } as u64);
                let st = unsafe { cm_op(17, &mut amc, eb) };
                if st == SiftStatus::Ok {
                    c.b[0] = amc.b[0];
                    c.u[0] = info.u[1];
                }
                st
            }
        },
        15 if c.i[0] == 3 => {
            let idx = c.p[0];
            let mut rekeyed = false;
            let st = unsafe {
                crate::r3_tbl2_ffi::col_am_rel::sift_rs_col_rekey(
                    idx,
                    c.i[1] as c_int,
                    c.p[1].cast(),
                    c.p[2].cast(),
                    &mut rekeyed,
                    eb,
                )
            };
            if st != SiftStatus::Ok || rekeyed {
                return st;
            }
            let mut qname = ptr::null_mut();
            let st = unsafe {
                sift_r3_proj_source_qualname(
                    crate::r3_col_ffi::am_host_a::sift_cpg_rel_oid(idx),
                    &mut qname,
                    eb,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let iname = unsafe { cstr_lossy(sift_cpg_rel_name(idx)) };
            let from = unsafe { cstr_lossy(c.p[1].cast()) };
            let to = unsafe { cstr_lossy(c.p[2].cast()) };
            let qn = unsafe { cstr_lossy(qname) };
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
            unsafe {
                sift_cpg_ereport_msg(NOTICE_ELEVEL, msg.as_ptr(), det.as_ptr(), hint.as_ptr(), eb)
            }
        }
        15 if c.i[0] == 4 => unsafe {
            crate::r3_f1_ct_ffi::ks_rel::sift_rs_ks_follow_names(c.u[0] as u32, eb)
        },
        _ => unsafe { nm_op(op, c, eb) },
    }
}

// ---- sift_names_rewrite_expr + suggest_spec + SQL dispatchers ----

pub(crate) unsafe fn rewrite_expr_try(
    text: *const c_char,
    from: *const c_char,
    to: *const c_char,
    out: *mut *mut c_char,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, text as *mut c_void)
        .p(1, from as *mut c_void);
    let st = unsafe { nm_op(20, &mut c, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        *out = sift_rs_names_splice_expr(
            c.p[2].cast(),
            7, // strlen("SELECT ")
            c.p[3].cast(),
            c.i[0] as c_int,
            to,
        );
    }
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_names_rewrite_expr(
    text: *const c_char,
    from: *const c_char,
    to: *const c_char,
) -> *mut c_char {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            rewrite_expr_try(text, from, to, out, eb)
        })
    }
}

pub(crate) unsafe fn suggest_spec_try(
    rel: *mut c_void,
    attno: i16,
    col: *const c_char,
    count: c_int,
    ncols: *mut c_int,
    ngroups: *mut c_int,
    sample: *const c_void,
    out: *mut *mut c_char,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let tree = sift_rs_suggest_new(unsafe { *ncols }, unsafe { *ngroups });
    let mut c = CpgCall::default()
        .p(0, rel)
        .p(1, sample as *mut c_void)
        .p(2, tree.cast())
        .p(3, sift_rs_suggest_walk_doc as *mut c_void)
        .p(4, sift_rs_suggest_docs as *mut c_void)
        .i(0, attno as i64)
        .i(1, count as i64);
    let st = unsafe { nm_op(22, &mut c, eb) };
    let mut result = ptr::null_mut();
    let mut final_st = st;
    if final_st == SiftStatus::Ok {
        result = unsafe { sift_rs_suggest_emit(tree, col, ncols, ngroups) };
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_suggest_spec(
    rel: *mut c_void,
    attno: i16,
    col: *const c_char,
    count: c_int,
    ncols: *mut c_int,
    ngroups: *mut c_int,
    sample: *const c_void,
) -> *mut c_char {
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            suggest_spec_try(rel, attno, col, count, ncols, ngroups, sample, out, eb)
        })
    }
}

pub(crate) unsafe fn names_sql_dispatch(
    id: i32,
    fcinfo: *mut c_void,
    out: *mut usize,
    isnull: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    match id {
        40 => {
            unsafe { *isnull = true };
            unsafe { sift_rs_col_names_before(fcinfo, eb) }
        }
        41 => {
            unsafe { *out = sift_rs_names_is_following() as usize };
            SiftStatus::Ok
        }
        42 => {
            unsafe { *isnull = true };
            let mut qc = CpgCall::default();
            qc.p[0] = fcinfo;
            unsafe { cm_q(8, &mut qc) };
            if !qc.b[0] {
                return unsafe {
                    sift_r3_raise_err_try(
                        7,
                        c"not fired by the event trigger manager".as_ptr(),
                        ptr::null(),
                        ptr::null(),
                        eb,
                    )
                };
            }
            let stmt = qc.p[1];
            let mut sc = CpgCall::default()
                .p(0, stmt)
                .p(1, sift_rs_col_names_follow_ddl as *mut c_void)
                .p(2, sift_rs_names_set_following as *mut c_void)
                .p(3, sift_rs_names_before_clear as *mut c_void);
            unsafe { nm_op(21, &mut sc, eb) }
        }
        43 | 44 => {
            if unsafe { sift_cpg_arg_isnull(fcinfo, 0) } {
                unsafe { *isnull = true };
                return SiftStatus::Ok;
            }
            let fn_nm = if id == 43 {
                "sift._names_expr"
            } else {
                "sift._names_exprs"
            };
            for (i, nm) in [(1, "from_name"), (2, "to_name")] {
                if unsafe { sift_cpg_arg_isnull(fcinfo, i) } {
                    let msg = CString::new(format!("{fn_nm}: {nm} must not be null")).unwrap();
                    return unsafe {
                        sift_r3_raise_err_try(1, msg.as_ptr(), ptr::null(), ptr::null(), eb)
                    };
                }
            }
            let (mut from, mut to) = (ptr::null_mut(), ptr::null_mut());
            let st = unsafe { sift_cpg_arg_cstr(fcinfo, 1, &mut from, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let st = unsafe { sift_cpg_arg_cstr(fcinfo, 2, &mut to, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            if id == 43 {
                let mut s0 = ptr::null_mut();
                let st = unsafe { sift_cpg_arg_cstr(fcinfo, 0, &mut s0, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let mut res = ptr::null_mut();
                let st = unsafe { rewrite_expr_try(s0, from, to, &mut res, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                return unsafe { crate::r3_col_ffi::pg_prim::cstr_to_text_z(res, out, eb) };
            }
            let mut c = CpgCall::default()
                .p(0, fcinfo)
                .p(1, from.cast())
                .p(2, to.cast());
            let st = unsafe { nm_op(23, &mut c, eb) };
            if st == SiftStatus::Ok {
                unsafe { *out = c.u[0] as usize };
            }
            st
        }
        45 => {
            if unsafe { sift_cpg_arg_isnull(fcinfo, 1) } {
                unsafe { *isnull = true };
                return SiftStatus::Ok;
            }
            for (i, nm) in [(0, "option"), (2, "from_name"), (3, "to_name")] {
                if unsafe { sift_cpg_arg_isnull(fcinfo, i) } {
                    let msg =
                        CString::new(format!("sift._names_option: {nm} must not be null")).unwrap();
                    return unsafe {
                        sift_r3_raise_err_try(1, msg.as_ptr(), ptr::null(), ptr::null(), eb)
                    };
                }
            }
            let (mut opt, mut val, mut from, mut to) = (
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            for (i, dst) in [(0, &mut opt), (1, &mut val), (2, &mut from), (3, &mut to)] {
                let st = unsafe { sift_cpg_arg_cstr(fcinfo, i, dst, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            let written = unsafe { sift_names_list_option(opt, val, from, to) };
            let res = if !written.is_null() { written } else { val };
            unsafe { crate::r3_col_ffi::pg_prim::cstr_to_text_z(res, out, eb) }
        }
        46 => {
            for (i, nm) in [(0, "rel"), (1, "column_name")] {
                if unsafe { sift_cpg_arg_isnull(fcinfo, i) } {
                    let msg =
                        CString::new(format!("sift.suggest_paths: {nm} must not be null")).unwrap();
                    return unsafe {
                        sift_r3_raise_err_try(1, msg.as_ptr(), ptr::null(), ptr::null(), eb)
                    };
                }
            }
            let sample = if unsafe { sift_cpg_arg_isnull(fcinfo, 2) } {
                2000
            } else {
                unsafe { sift_cpg_arg_i32(fcinfo, 2) }
            };
            let mut relid = 0u32;
            let st =
                unsafe { sift_cpg_rel_must_exist(sift_cpg_arg_oid(fcinfo, 0), &mut relid, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut col = ptr::null_mut();
            let st = unsafe { sift_cpg_arg_cstr(fcinfo, 1, &mut col, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            if !(1..=100_000).contains(&sample) {
                return unsafe {
                    sift_r3_raise_err_try(
                        1,
                        c"sample must be between 1 and 100000".as_ptr(),
                        ptr::null(),
                        ptr::null(),
                        eb,
                    )
                };
            }
            let mut rel = ptr::null_mut();
            let st = unsafe { sift_cpg_table_open(relid, ACCESS_SHARE_LOCK, &mut rel, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let rk = unsafe { sift_cpg_rel_kind(rel) } as u8;
            if rk != b'r' && rk != b'm' {
                let rn = unsafe { cstr_lossy(sift_cpg_rel_name(rel)) };
                let msg = CString::new(format!("\"{rn}\" is not a table")).unwrap();
                unsafe { sift_cpg_table_close(rel, ACCESS_SHARE_LOCK) };
                return unsafe {
                    sift_r3_raise_err_try(8, msg.as_ptr(), ptr::null(), ptr::null(), eb)
                };
            }
            let mut ac = CpgCall::default().p(0, rel).p(1, col.cast());
            let st = unsafe { nm_op(24, &mut ac, eb) };
            if st != SiftStatus::Ok {
                unsafe { sift_cpg_table_close(rel, ACCESS_SHARE_LOCK) };
                return st;
            }
            let attno = ac.i[0] as i16;
            if attno == 0 {
                let cs = unsafe { cstr_lossy(col) };
                let msg = CString::new(format!("column \"{cs}\" does not exist")).unwrap();
                unsafe { sift_cpg_table_close(rel, ACCESS_SHARE_LOCK) };
                return unsafe {
                    sift_r3_raise_err_try(5, msg.as_ptr(), ptr::null(), ptr::null(), eb)
                };
            }
            if ac.u[0] as u32 != JSONBOID {
                let cs = unsafe { cstr_lossy(col) };
                let msg = CString::new(format!("column \"{cs}\" is not jsonb")).unwrap();
                unsafe { sift_cpg_table_close(rel, ACCESS_SHARE_LOCK) };
                return unsafe {
                    sift_r3_raise_err_try(14, msg.as_ptr(), ptr::null(), ptr::null(), eb)
                };
            }
            if ac.b[0] {
                let cs = unsafe { cstr_lossy(col) };
                let msg = CString::new(format!(
                    "column \"{cs}\" is a virtual generated column: no row stores its documents"
                ))
                .unwrap();
                let hint = c"Ask for the paths of the column it is computed from.";
                unsafe { sift_cpg_table_close(rel, ACCESS_SHARE_LOCK) };
                return unsafe {
                    sift_r3_raise_err_try(2, msg.as_ptr(), ptr::null(), hint.as_ptr(), eb)
                };
            }
            let (mut ncols, mut ngroups) = (0, 0);
            let mut res = ptr::null_mut();
            let st = unsafe {
                suggest_spec_try(
                    rel,
                    attno,
                    col,
                    sample,
                    &mut ncols,
                    &mut ngroups,
                    ptr::null(),
                    &mut res,
                    eb,
                )
            };
            unsafe { sift_cpg_table_close(rel, ACCESS_SHARE_LOCK) };
            if st != SiftStatus::Ok {
                return st;
            }
            if res.is_null() {
                unsafe { *isnull = true };
                return SiftStatus::Ok;
            }
            unsafe { crate::r3_col_ffi::pg_prim::cstr_to_text_z(res, out, eb) }
        }
        _ => SiftStatus::ErrInvalidParam,
    }
}
