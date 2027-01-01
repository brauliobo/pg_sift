use crate::am::relation_access::{
    NO_LOCK, cm_rel_info, sift_cpg_arg_cstr, sift_cpg_rel_must_exist, sift_r3_proj_quote_ident,
    sift_r3_proj_source_qualname, sift_r3_raise_err_try,
};
use crate::common::{cstr_lossy, raise_err_with_hint};
use crate::host::f1::{sift_conn_parse, sift_conn_specs_free};
use crate::host::f2_store::sift_rs_shred_spec_parse;
use crate::host::sys::{
    sift_names_list_option, sift_rs_names_before_clear, sift_rs_names_is_following,
    sift_rs_names_rewrite_option_for_am, sift_rs_names_set_following, sift_rs_names_splice_expr,
};
use crate::host::types::SiftNameChange;
use crate::leaves::access;
use crate::names_driver::{sift_rs_col_names_before, sift_rs_col_names_follow_ddl};
use crate::pg_prim::sift_cpg_ereport_msg;
use crate::scope::declaration::NOTICE_ELEVEL;
use crate::scope_options::{ScopeDecl, ScopeRelDecl, checked_scope};
use crate::suggest_walk::sift_rs_suggest_walk_doc;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftColSample;
use sift_abi::pg::JSONBOID;
use sift_abi::{HostCallInfo, HostRel, SiftErrBuf, SiftStatus};
use sift_col_am::col_names_orch::{
    ConnItem, ListLookupItem, NameChange, ScopeItem, ScopeRelRef, rewrite_connect, rewrite_list_lookup, rewrite_pairs,
    rewrite_scope,
};
use sift_col_am::names_text::NamesMode;
use sift_host::SiftError;
use sift_pg_base::cstr::cstring_lossy;
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_base::guard::{host_out, opt_slice};
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{CallArgs, LockMode, OpenRel, RelFields, TableRel};
use sift_pg_core::sys::root::col::suggest::{sift_rs_suggest_docs, sift_rs_suggest_emit, sift_rs_suggest_new};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct CListLookupItem {
    list_path: *const c_char,
    fk: *const c_char,
    schema0: *const c_char,
    rel0: *const c_char,
    entity_pk: *const c_char,
    entity_attr: *const c_char,
    schema1: *const c_char,
    rel1: *const c_char,
    lk_attr: *const c_char,
    key0: *const c_char,
    key1: *const c_char,
    raw0: *const c_char,
    raw1: *const c_char,
    out0: *const c_char,
    out1: *const c_char,
    where_sql: *const c_char,
    bypass: *const c_char,
}

pub unsafe fn sift_flip7_quote_identifier(ident: &CStr) -> &CStr {
    // PostgreSQL returns the input or a copy in the current context.
    unsafe { sift_r3_proj_quote_ident(ident).ok().filter(|p| !p.is_null()).map_or(ident, |p| CStr::from_ptr(p)) }
}

pub unsafe fn rewrite_option(mode: NamesMode, text: &CStr, host: u32, chg: &SiftNameChange) -> Option<String> {
    // The DDL command owns the change strings throughout this rewrite.
    unsafe {
        let change = NameChange {
            kind: chg.kind as i32,
            relid: chg.relid,
            from_schema: cstr_or_empty(chg.from_schema),
            from: cstr_or_empty(chg.from),
            to_schema: cstr_or_empty(chg.to_schema),
            to: cstr_or_empty(chg.to),
        };
        let opt_str = |p: *const c_char| (!p.is_null()).then(|| cstr_or_empty(p).to_owned());
        let mut resolve = |schema: Option<&str>, name: &str| {
            let schema = schema.map(cstring_lossy);
            crate::common::resolve_scope_rel(host, schema.as_deref(), &cstring_lossy(name), NO_LOCK, true).unwrap_or(0)
        };
        let mut quote =
            |ident: &str| sift_flip7_quote_identifier(&cstring_lossy(ident)).to_str().unwrap_or("").to_owned();
        let namespace = || {
            host_out(ptr::null_mut(), |o, eb| access::sift_cm_names_namespace(u64::from(host), o, eb))
                .map_or("", |p| cstr_or_empty(p.cast()))
        };
        match mode {
            NamesMode::Connect => {
                let all = sift_conn_parse(text.as_ptr(), &mut ptr::null());
                let specs = all.as_ref()?;
                let mut items: Vec<_> = specs.c[..specs.n as usize]
                    .iter()
                    .map(|&p| {
                        let s = &*p;
                        ConnItem {
                            fk: cstr_or_empty(s.fk).to_owned(),
                            parent_schema: opt_str(s.parent_schema),
                            parent_table: cstr_or_empty(s.parent_table).to_owned(),
                            parent_key: cstr_or_empty(s.parent_key).to_owned(),
                        }
                    })
                    .collect();
                let automatic = specs.automatic;
                sift_conn_specs_free(all);
                rewrite_connect(automatic, &mut items, host, namespace(), &change, &mut resolve, &mut quote)
            }
            NamesMode::Scope => {
                let parsed = checked_scope(Some(text), &mut SiftErrBuf::default())?;
                let mut items: Vec<_> = parsed.into_iter().map(scope_item).collect();
                rewrite_scope(&mut items, host, namespace(), &change, &mut resolve, &mut quote)
            }
            NamesMode::Pairs => {
                let wrapped = cstring_lossy(format!("_scope: member -> {}", text.to_string_lossy()));
                let parsed = checked_scope(Some(&wrapped), &mut SiftErrBuf::default())?;
                let [sv] = <[_; 1]>::try_from(parsed).ok()?;
                let mut s = scope_item(sv);
                rewrite_pairs(
                    &mut s.rel,
                    &mut s.joined,
                    &mut s.via,
                    host,
                    namespace(),
                    &change,
                    &mut resolve,
                    &mut quote,
                )
            }
            NamesMode::ListLookup => {
                let mut it = CListLookupItem::default();
                host_result!(access::sift_cm_names_lookup_list(text.as_ptr().cast_mut().cast(), (&raw mut it).cast()))
                    .ok()?;
                let mut d = ListLookupItem {
                    list_path: cstr_or_empty(it.list_path).to_owned(),
                    fk: cstr_or_empty(it.fk).to_owned(),
                    schema0: opt_str(it.schema0),
                    rel0: cstr_or_empty(it.rel0).to_owned(),
                    entity_pk: cstr_or_empty(it.entity_pk).to_owned(),
                    entity_attr: cstr_or_empty(it.entity_attr).to_owned(),
                    schema1: opt_str(it.schema1),
                    rel1: cstr_or_empty(it.rel1).to_owned(),
                    lk_attr: cstr_or_empty(it.lk_attr).to_owned(),
                    key: [opt_str(it.key0), opt_str(it.key1)],
                    raw: [opt_str(it.raw0), opt_str(it.raw1)],
                    out: [opt_str(it.out0), opt_str(it.out1)],
                    where_sql: opt_str(it.where_sql),
                    bypass: opt_str(it.bypass),
                };

                let mut paths = |lp: &str, from: &str, to: &str| {
                    opt_str(sift_names_list_option(
                        c"paths".as_ptr(),
                        cstring_lossy(lp).as_ptr(),
                        cstring_lossy(from).as_ptr(),
                        cstring_lossy(to).as_ptr(),
                    ))
                };
                let mut expr = |w: &str, from: &str, to: &str| {
                    rewrite_expr_try(&cstring_lossy(w), &cstring_lossy(from), &cstring_lossy(to))
                        .map_or_else(|_| w.to_owned(), |p| cstr_or_empty(p).to_owned())
                };
                rewrite_list_lookup(&mut d, host, namespace(), &change, &mut resolve, &mut quote, &mut paths, &mut expr)
            }
            _ => None,
        }
    }
}

fn scope_item(s: ScopeDecl) -> ScopeItem {
    let rel = |r: ScopeRelDecl| ScopeRelRef {
        schema: r.schema,
        name: r.name,
        a: r.col_a,
        b: Some(r.col_b),
        index_name: r.index_name,
    };
    ScopeItem {
        key_name: s.key_name,
        fk: s.fk,
        rel: rel(s.rel),
        joined: s.joined.map(rel),
        via: s.via.map(rel),
        cols: s.cols,
        max_multiplicity: s.max_multiplicity.unwrap_or_default(),
    }
}

pub unsafe fn sift_flip7_names_renamed_options_walk(index: &HostRel, chg: &SiftNameChange) -> *mut sift_abi::PgList {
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

unsafe fn rewrite_expr_try(text: &CStr, from: &CStr, to: &CStr) -> Result<*mut c_char, SiftError> {
    let (mut c_i0, mut c_p2, mut c_p3) = (0i64, ptr::null_mut(), ptr::null_mut());
    // SAFETY: caller guarantees `text`, `from`, and `to` are valid C strings.
    unsafe {
        host_result!(access::sift_cm_names_expression_refs(
            from.as_ptr().cast_mut().cast(),
            text.as_ptr().cast_mut().cast(),
            &mut c_p2,
            &mut c_p3,
            &mut c_i0,
        ))?;
        Ok(sift_rs_names_splice_expr(c_p2.cast(), 7, c_p3.cast(), c_i0 as c_int, to.as_ptr()))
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
            *out = rewrite_expr_try(CStr::from_ptr(text), CStr::from_ptr(from), CStr::from_ptr(to))?;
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
                host_result!(access::sift_cm_names_check_rename(
                    info.statement,
                    (sift_rs_names_set_following as *mut u8).cast(),
                    (sift_rs_col_names_follow_ddl as *mut u8).cast(),
                    (sift_rs_names_before_clear as *mut u8).cast(),
                ))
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
                    *out = crate::pg_prim::text_datum_bytes(sift_pg_base::cstr::cstr_bytes(rewrite_expr_try(
                        CStr::from_ptr(arg_cstr(0)?),
                        CStr::from_ptr(from),
                        CStr::from_ptr(to),
                    )?))?;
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
                *out = crate::pg_prim::text_datum_bytes(sift_pg_base::cstr::cstr_bytes(if !written.is_null() {
                    written
                } else {
                    val
                }))?;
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
                    *out = crate::pg_prim::text_datum_bytes(sift_pg_base::cstr::cstr_bytes(res))?;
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
