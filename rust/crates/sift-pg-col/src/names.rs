use crate::am::relation_access::{
    NO_LOCK, cm_rel_info, sift_cpg_arg_cstr, sift_cpg_mcxt_current, sift_cpg_rel_must_exist, sift_r3_proj_quote_ident,
    sift_r3_proj_source_qualname, sift_r3_raise_err_try,
};
use crate::common::{cstr_lossy, raise_err_with_hint};
use crate::host::agg::{
    sift_rs_scope_parse, sift_rs_scope_parsed_col, sift_rs_scope_parsed_drop, sift_rs_scope_parsed_get,
    sift_rs_scope_parsed_len,
};
use crate::host::f1::{sift_conn_parse, sift_conn_specs_free};
use crate::host::f2_store::sift_rs_shred_spec_parse;
use crate::host::sys::{
    sift_names_list_option, sift_rs_names_is_following, sift_rs_names_rewrite_option_for_am, sift_rs_names_splice_expr,
};
use crate::host::types::SiftNameChange;
use crate::host::types::agg::{SiftRsScopeRelView, SiftRsScopeSpecView};
use crate::leaves::access;
use crate::names_driver::{sift_rs_col_names_before, sift_rs_col_names_follow_ddl};
use crate::pg_prim::sift_cpg_ereport_msg;
use crate::scope::declaration::NOTICE_ELEVEL;
use crate::suggest_walk::sift_rs_suggest_walk_doc;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftColSample;
use sift_abi::pg::JSONBOID;
use sift_abi::{HostCallInfo, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{host_out, opt_slice};
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{CallArgs, LockMode, OpenRel, RelFields, TableRel};
use sift_pg_core::sys::crt::col_names_orch::{
    CConnItem, CListLookupItem, CNameChange, CScopeItem, CScopeRel, SiftRsNamesRewriteConnectArgs,
    SiftRsNamesRewriteListLookupArgs, SiftRsNamesRewritePairsArgs, sift_rs_names_rewrite_connect,
    sift_rs_names_rewrite_list_lookup, sift_rs_names_rewrite_pairs, sift_rs_names_rewrite_scope,
};
use sift_pg_core::sys::root::col::suggest::{sift_rs_suggest_docs, sift_rs_suggest_emit, sift_rs_suggest_new};
pub unsafe fn sift_flip7_quote_identifier(ident: *const c_char) -> *const c_char {
    // SAFETY: caller guarantees `ident` is a valid C string.
    unsafe { sift_r3_proj_quote_ident(ident) }.unwrap_or(ident)
}

unsafe fn names_resolve_quiet(host: u32, schema: *const c_char, name: *const c_char) -> u32 {
    // SAFETY: caller guarantees `schema` and `name` are null or valid C strings.
    unsafe { crate::common::resolve_scope_rel(host, schema, name, NO_LOCK, true) }.unwrap_or(0)
}

unsafe fn names_opt_quiet(
    opt: *const c_char,
    text: *const c_char,
    from: *const c_char,
    to: *const c_char,
) -> *const c_char {
    // SAFETY: caller guarantees all C strings are valid.
    unsafe { sift_names_list_option(opt, text, from, to) }
}

unsafe fn names_expr_quiet(text: *const c_char, from: *const c_char, to: *const c_char) -> *const c_char {
    // SAFETY: caller guarantees all C strings are valid.
    unsafe { rewrite_expr_try(text, from, to) }.map_or(text, |p| p.cast_const())
}

fn host_ns_name(host: u32) -> *const c_char {
    // SAFETY: `host` is a relation OID; `sift_cm_names_namespace` returns a C string in the current context.
    host_out(ptr::null_mut(), |o, eb| unsafe { access::sift_cm_names_namespace(u64::from(host), o, eb) })
        .map_or(c"".as_ptr(), |p| p.cast())
}

pub unsafe fn sift_flip7_names_connect_text(text: *const c_char, host: u32, chg: *const SiftNameChange) -> *mut c_char {
    // SAFETY: caller guarantees `text` and `chg` are valid for this call.
    unsafe {
        let mut err = ptr::null();
        let all = sift_conn_parse(text, &mut err);
        if all.is_null() {
            return ptr::null_mut();
        }
        let n = (*all).n as usize;
        let mut items = Vec::with_capacity(n);
        for i in 0..n {
            let s = &*(*all).c[i];
            items.push(CConnItem {
                fk: s.fk,
                parent_schema: s.parent_schema,
                parent_table: s.parent_table,
                parent_key: s.parent_key,
            });
        }
        let now_schema = cstr_lossy(host_ns_name(host));
        let res = chg.cast::<CNameChange>().as_ref().map_or(ptr::null_mut(), |c| {
            sift_rs_names_rewrite_connect(SiftRsNamesRewriteConnectArgs {
                mcxt: sift_cpg_mcxt_current(),
                automatic: (*all).automatic,
                items: &items[..n],
                host,
                now_schema: &now_schema,
                c,
                resolve_cb: names_resolve_quiet,
                quote_cb: sift_flip7_quote_identifier,
            })
        });
        sift_conn_specs_free(all);
        res
    }
}

fn conv_scope_rel(r: SiftRsScopeRelView) -> CScopeRel {
    CScopeRel { schema: r.schema, name: r.name, a: r.a, b: r.b, index_name: r.index_name }
}

pub unsafe fn sift_flip7_names_scope_text(text: *const c_char, host: u32, chg: *const SiftNameChange) -> *mut c_char {
    // SAFETY: caller guarantees `text` and `chg` are valid for this call.
    unsafe {
        let (mut parsed, mut eb) = (ptr::null_mut(), SiftErrBuf::default());
        if sift_rs_scope_parse(text, &mut parsed, &mut eb) != SiftStatus::Ok || parsed.is_null() {
            return ptr::null_mut();
        }
        let n = sift_rs_scope_parsed_len(parsed) as usize;
        let mut col_vecs: Vec<Vec<*const c_char>> = Vec::with_capacity(n);
        let mut items: Vec<CScopeItem> = Vec::with_capacity(n);
        for i in 0..n {
            let mut sv = <SiftRsScopeSpecView as sift_pg_base::zero::FromZeros>::new_zeroed();
            if !sift_rs_scope_parsed_get(parsed, i as c_int, &mut sv) {
                continue;
            }
            let cs: Vec<_> = (0..sv.ncols).map(|k| sift_rs_scope_parsed_col(parsed, i as c_int, k)).collect();
            let cols_ptr = if cs.is_empty() { ptr::null() } else { cs.as_ptr() };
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
        let now_schema = cstr_lossy(host_ns_name(host));
        let res = chg.cast::<CNameChange>().as_ref().map_or(ptr::null_mut(), |c| {
            sift_rs_names_rewrite_scope(
                sift_cpg_mcxt_current(),
                &items[..n],
                host,
                &now_schema,
                c,
                names_resolve_quiet,
                sift_flip7_quote_identifier,
            )
        });
        sift_rs_scope_parsed_drop(parsed.cast());
        res
    }
}

pub unsafe fn sift_flip7_names_pairs_text(text: *const c_char, host: u32, chg: *const SiftNameChange) -> *mut c_char {
    // SAFETY: caller guarantees `text` and `chg` are valid for this call.
    unsafe {
        let wrapped = sift_pg_base::cstr::cstring_lossy(format!("_scope: member -> {}", cstr_lossy(text)));
        let (mut parsed, mut eb) = (ptr::null_mut(), SiftErrBuf::default());
        if sift_rs_scope_parse(wrapped.as_ptr(), &mut parsed, &mut eb) != SiftStatus::Ok
            || parsed.is_null()
            || sift_rs_scope_parsed_len(parsed) != 1
        {
            if !parsed.is_null() {
                sift_rs_scope_parsed_drop(parsed.cast());
            }
            return ptr::null_mut();
        }
        let mut sv = <SiftRsScopeSpecView as sift_pg_base::zero::FromZeros>::new_zeroed();
        sift_rs_scope_parsed_get(parsed, 0, &mut sv);
        let (r, j, v) = (conv_scope_rel(sv.rel), conv_scope_rel(sv.joined), conv_scope_rel(sv.via));
        let now_schema = cstr_lossy(host_ns_name(host));
        let res = chg.cast::<CNameChange>().as_ref().map_or(ptr::null_mut(), |c| {
            sift_rs_names_rewrite_pairs(SiftRsNamesRewritePairsArgs {
                mcxt: sift_cpg_mcxt_current(),
                rel: &r,
                joined: sv.has_joined.then_some(&j),
                via: sv.has_joined.then_some(&v),
                host,
                now_schema: &now_schema,
                c,
                resolve_cb: names_resolve_quiet,
                quote_cb: sift_flip7_quote_identifier,
            })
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
    // SAFETY: caller guarantees `text` and `chg` are valid for this call.
    unsafe {
        let (mut it, mut eb) = (CListLookupItem::default(), SiftErrBuf::default());
        if access::sift_cm_names_lookup_list(text.cast_mut().cast(), (&raw mut it).cast(), &mut eb) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let now_schema = cstr_lossy(host_ns_name(host));
        chg.cast::<CNameChange>().as_ref().map_or(ptr::null_mut(), |c| {
            sift_rs_names_rewrite_list_lookup(SiftRsNamesRewriteListLookupArgs {
                mcxt: sift_cpg_mcxt_current(),
                item: &it,
                host,
                now_schema: &now_schema,
                c,
                resolve_cb: names_resolve_quiet,
                quote_cb: sift_flip7_quote_identifier,
                opt_cb: names_opt_quiet,
                expr_cb: names_expr_quiet,
            })
        })
    }
}

pub unsafe fn sift_flip7_names_renamed_options_walk(
    index: &HostRel,
    chg: *const SiftNameChange,
) -> *mut sift_abi::PgList {
    // SAFETY: `index` is an open relation; caller guarantees `chg` is valid.
    unsafe {
        let mut eb = SiftErrBuf::default();
        let info = cm_rel_info(index.as_ptr());
        let mut ac_res = ptr::null_mut();
        if access::sift_cm_names_am_name(u64::from(info.am), &mut ac_res, &mut eb) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let amname: *const c_char = ac_res.cast();
        let (mut rc_b0, mut rc_u0) = (false, 0u64);
        if access::sift_cm_relation_options(index.as_ptr().cast(), &mut rc_b0, &mut rc_u0, &mut eb) != SiftStatus::Ok
            || rc_b0
        {
            return ptr::null_mut();
        }
        let (mut uc_i1, mut uc_p0) = (0i64, ptr::null_mut());
        if access::sift_cm_option_pairs(rc_u0, &mut uc_p0, &mut uc_i1, &mut eb) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let mut out_list: *mut c_void = ptr::null_mut();
        let pairs: *const crate::host::types::CDefPair = uc_p0.cast();
        for p in opt_slice(pairs, uc_i1 as usize) {
            if p.val.is_null() {
                continue;
            }
            let text = sift_rs_names_rewrite_option_for_am(p.name, amname, p.val, info.heap_oid, chg);
            if !text.is_null() {
                let mut lc_res = out_list;
                if access::sift_cm_names_append_option(p.name.cast_mut().cast(), text.cast(), &mut lc_res, &mut eb)
                    != SiftStatus::Ok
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
) -> Result<*mut c_char, SiftError> {
    let (mut c_i0, mut c_p2, mut c_p3) = (0i64, ptr::null_mut(), ptr::null_mut());
    // SAFETY: caller guarantees `text`, `from`, and `to` are valid C strings.
    unsafe {
        host_result!(access::sift_cm_names_expression_refs(
            from.cast_mut().cast(),
            text.cast_mut().cast(),
            &mut c_p2,
            &mut c_p3,
            &mut c_i0,
        ))?;
        Ok(sift_rs_names_splice_expr(c_p2.cast(), 7, c_p3.cast(), c_i0 as c_int, to))
    }
}

pub unsafe extern "C" fn sift_names_rewrite_expr(
    text: *const c_char,
    from: *const c_char,
    to: *const c_char,
) -> *mut c_char {
    // SAFETY: C caller guarantees `text`, `from`, and `to` are valid C strings.
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = rewrite_expr_try(text, from, to)?;
            Ok(())
        })
    }
}

pub unsafe fn suggest_spec_try(
    rel: &HostRel,
    attno: i16,
    col: *const c_char,
    count: c_int,
    counts: (*mut c_int, *mut c_int),
    sample: *const c_void,
) -> Result<*mut c_char, SiftError> {
    let (ncols, ngroups) = counts;
    // SAFETY: `rel` is an open relation; caller guarantees `col`, `ncols`, `ngroups`, and nullable `sample` are valid.
    unsafe {
        let mut tree = sift_rs_suggest_new(*ncols, *ngroups);
        let res = (|| -> Result<*mut c_char, SiftError> {
            host_result!(access::sift_cm_names_sample(
                rel.as_ptr().cast(),
                sample.cast_mut().cast(),
                (&raw mut tree).cast(),
                (sift_rs_suggest_walk_doc as *mut u8).cast(),
                (sift_rs_suggest_docs as *mut u8).cast(),
                i64::from(attno),
                i64::from(count),
            ))?;
            let result = sift_rs_suggest_emit(&mut tree, col, ncols, ngroups);
            if !result.is_null() {
                let mut spec = ptr::null_mut();
                host_result!(sift_rs_shred_spec_parse(result, false, &mut spec))?;
            }
            Ok(result)
        })();
        res
    }
}

pub unsafe fn sift_col_suggest_spec(
    rel: &HostRel,
    attno: i16,
    col: *const c_char,
    count: c_int,
    ncols: *mut c_int,
    ngroups: *mut c_int,
    sample: *const SiftColSample,
) -> *mut c_char {
    // SAFETY: `rel` is open; caller guarantees pointers are valid with no `Drop` frames on the stack.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), ptr::null_mut(), |out| {
            *out = suggest_spec_try(rel, attno, col, count, (ncols, ngroups), sample.cast())?;
            Ok(())
        })
    }
}

fn require_names_args(fcinfo: &HostCallInfo, function: &str, args: &[(i32, &str)]) -> Result<(), SiftError> {
    for &(i, name) in args {
        if fcinfo.args().is_null(i as usize) {
            let msg = sift_pg_base::cstr::cstring_lossy(format!("{function}: the argument {name} must not be NULL"));
            // SAFETY: `msg` is a valid NUL-terminated C string.
            unsafe { host_result!(sift_r3_raise_err_try(20, msg.as_ptr(), ptr::null(), ptr::null()))? };
        }
    }
    Ok(())
}

fn raise_err_msg(code: c_int, msg: &str) -> Result<(), SiftError> {
    let msg = sift_pg_base::cstr::cstring_lossy(msg);
    // SAFETY: `msg` is a valid NUL-terminated C string.
    unsafe { host_result!(sift_r3_raise_err_try(code, msg.as_ptr(), ptr::null(), ptr::null())) }
}

pub fn names_sql_dispatch(id: i32, fcinfo: &HostCallInfo, out: &mut usize, isnull: &mut bool) -> Result<(), SiftError> {
    let arg_cstr = |i: i32| host_out(ptr::null_mut(), |o, eb| unsafe { sift_cpg_arg_cstr(fcinfo.as_ptr(), i, o, eb) });
    // SAFETY: `fcinfo` is a valid SQL call; returned C strings live in the current context.
    unsafe {
        match id {
            40 => {
                *isnull = true;
                sift_rs_col_names_before(fcinfo)
            }
            41 => {
                *out = usize::from(sift_rs_names_is_following());
                Ok(())
            }
            42 => {
                *isnull = true;
                let info = access::sift_cm_trigger_info(fcinfo.as_ptr().cast());
                if !info.event_trigger {
                    return raise_err_msg(7, "not fired by the event trigger manager");
                }
                host_result!(access::sift_cm_names_check_rename(info.statement, sift_rs_col_names_follow_ddl))
            }
            43 | 44 => {
                if fcinfo.args().is_null(0) {
                    *isnull = true;
                    return Ok(());
                }
                let fn_nm = if id == 43 { "sift._names_expr" } else { "sift._names_exprs" };
                require_names_args(fcinfo, fn_nm, &[(1, "from_name"), (2, "to_name")])?;
                let (from, to) = (arg_cstr(1)?, arg_cstr(2)?);
                if id == 43 {
                    *out = crate::pg_prim::cstr_to_text_z(rewrite_expr_try(arg_cstr(0)?, from, to)?)?;
                    return Ok(());
                }
                *out = host_out(0u64, |o, eb| {
                    access::sift_cm_names_parse_options(fcinfo.as_ptr().cast(), from.cast(), to.cast(), o, eb)
                })? as usize;
                Ok(())
            }
            45 => {
                if fcinfo.args().is_null(1) {
                    *isnull = true;
                    return Ok(());
                }
                require_names_args(fcinfo, "sift._names_option", &[(0, "option"), (2, "from_name"), (3, "to_name")])?;
                let (opt, val, from, to) = (arg_cstr(0)?, arg_cstr(1)?, arg_cstr(2)?, arg_cstr(3)?);
                let written = sift_names_list_option(opt, val, from, to);
                *out = crate::pg_prim::cstr_to_text_z(if !written.is_null() { written } else { val })?;
                Ok(())
            }
            46 => {
                require_names_args(fcinfo, "sift.suggest_paths", &[(0, "rel"), (1, "column_name")])?;
                let sample = if fcinfo.args().is_null(2) { 2000 } else { fcinfo.args().value::<i32>(2) };
                let relid = host_out(0u32, |o, eb| sift_cpg_rel_must_exist(fcinfo.args().value::<u32>(0), o, eb))?;
                let col = arg_cstr(1)?;
                if !(1..=100_000).contains(&sample) {
                    return raise_err_msg(1, "sample must be between 1 and 100000");
                }
                let rel = OpenRel::<TableRel>::open(relid, LockMode::ACCESS_SHARE)?;
                let rk = rel.kind();
                if rk != b'r' && rk != b'm' {
                    return raise_err_msg(8, &format!("\"{}\" is not a table", rel.name()));
                }
                let (mut ac_b0, mut ac_i0, mut ac_u0) = (false, 0i64, 0u64);
                host_result!(access::sift_cm_names_suggest_info(
                    rel.as_ptr().cast(),
                    col.cast(),
                    &mut ac_i0,
                    &mut ac_u0,
                    &mut ac_b0,
                ))?;
                let attno = ac_i0 as i16;
                let cs = cstr_lossy(col);
                if attno == 0 {
                    return raise_err_msg(5, &format!("column \"{cs}\" does not exist"));
                }
                if ac_u0 as u32 != JSONBOID {
                    return raise_err_msg(14, &format!("column \"{cs}\" is not jsonb"));
                }
                if ac_b0 {
                    return raise_err_with_hint(
                        2,
                        &format!("column \"{cs}\" is a virtual generated column: no row stores its documents"),
                        "Ask for the paths of the column it is computed from.",
                    );
                }
                let (mut ncols, mut ngroups) = (0, 0);
                let res = suggest_spec_try(&rel, attno, col, sample, (&mut ncols, &mut ngroups), ptr::null())?;
                if res.is_null() {
                    *isnull = true;
                } else {
                    *out = crate::pg_prim::cstr_to_text_z(res)?;
                }
                Ok(())
            }
            _ => Err(SiftError::invalid("unknown names sql dispatch id")),
        }
    }
}

pub(crate) fn sift_cm_names_rekey_attribute(
    index2: &HostRel,
    pos: i64,
    from: &core::ffi::CStr,
    to: &core::ffi::CStr,
) -> Result<(), SiftError> {
    // SAFETY: `index2` is an open index relation and `from`/`to` are valid NUL-terminated C strings.
    unsafe {
        let mut rekeyed = false;
        crate::host::table::sift_rs_col_rekey(index2.as_ptr(), pos as c_int, from.as_ptr(), to.as_ptr(), &mut rekeyed)?;
        if rekeyed {
            return Ok(());
        }
        let qname = sift_r3_proj_source_qualname(index2.oid())?;
        let (iname, from_s, to_s, qn) =
            (index2.name(), from.to_string_lossy(), to.to_string_lossy(), cstr_lossy(qname));
        let msg = sift_pg_base::cstr::cstring_lossy(format!(
            "sift_col index \"{iname}\": its segments cannot follow the rename of column \"{from_s}\" to \"{to_s}\""
        ));
        let det = c"They do not hold the leaves the index names now, so it stays stale: reads refuse it until it is built again.";
        let hint = sift_pg_base::cstr::cstring_lossy(format!(
            "CREATE INDEX CONCURRENTLY a new index like this one, then DROP INDEX {qn}: no scan is lost."
        ));
        host_result!(sift_cpg_ereport_msg(NOTICE_ELEVEL, msg.as_ptr(), det.as_ptr(), hint.as_ptr()))
    }
}
