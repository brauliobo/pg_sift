use crate::f2::preagg::api::abi::{CColSchema, CListLookupSource};
use crate::preagg::pdl::*;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::subxact;
use std::ffi::CString;
mod predicate;
mod resolve;
pub use crate::preagg::pdl::lookup_ddl::predicate::*;
pub use crate::preagg::pdl::lookup_ddl::resolve::*;
pub(super) use crate::shared::CListLookupDecl;
const _: () = assert!(size_of::<CListLookupDecl>() == 136);
const _: () = assert!(core::mem::offset_of!(CListLookupDecl, where_sql) == 120);
const _: () = assert!(core::mem::offset_of!(CListLookupDecl, bypass) == 128);
pub(super) use crate::shared::CSchemaLeafMeta;
const _: () = assert!(size_of::<CSchemaLeafMeta>() == 24);
pub(crate) fn list_lookup_option_ptr(index: &sift_abi::HostRel) -> *const c_char {
    if rel_am(index.as_ptr()) == sift_pdl_preagg_am() {
        let opts = rel_options(index.as_ptr()).cast::<CPdlPreaggIndexOptions>();
        if opts.is_null() {
            return ptr::null();
        }
        return opt_str_at(opts.cast(), unsafe { (*opts).list_lookup });
    }
    let Ok(isc) = sift_pdl_pg_col_is_index(index.as_ptr().cast()) else {
        return ptr::null();
    };
    if isc == 0 {
        return ptr::null();
    }
    let Ok(co) = sift_pdl_pg_col_options(index.as_ptr().cast()) else {
        return ptr::null();
    };
    if co == 0 {
        return ptr::null();
    }
    let opts = co as *const u8;
    let off = sift_pdl_list_lookup(opts.cast());
    opt_str_at(opts.cast(), off)
}
pub(super) fn syntax_error(expected: &str) -> Result<(), SiftError> {
    ereport_err(PDL_ERR_SYNTAX, &format!("invalid list_lookup declaration: expected {expected}"), None, None)
}
pub unsafe extern "C" fn sift_rs_pdl_is_bypass_suffix(p: *const c_char) -> bool {
    crate::host::is_bypass_suffix(unsafe { sift_pg_base::guard::cstr_or_empty(p) })
}
pub(crate) fn list_lookup_parse_rs(p: *const c_char, unnest: *const c_char) -> Result<*mut c_void, SiftError> {
    unsafe {
        use crate::host::{LookupDeclErr, lookup_decl, parse_lookup_decl};
        use sift_pg_base::pg::{McxtOps as _, McxtRef, xact};
        let input = sift_pg_base::guard::cstr_or_empty(p);
        let unnest = (!unnest.is_null()).then(|| sift_pg_base::guard::cstr_or_empty(unnest));
        let parsed = match parse_lookup_decl(input, unnest) {
            Ok(decl) => decl,
            Err(LookupDeclErr::UnclosedQuote) => {
                return ereport_err(PDL_ERR_INVALID_PARAM, "unterminated quoted identifier", None, None)
                    .map(|_| ptr::null_mut());
            }
            Err(LookupDeclErr::Expected(token)) => return syntax_error(token).map(|_| ptr::null_mut()),
        };
        let cx = McxtRef::from_raw(xact::current_context());
        let d = cx.boxed(lookup_decl(cx, &parsed)?)?.into_raw();
        if let Some(tail) = parsed.where_tail {
            let where_tail = sift_pg_base::cstr::cstring_lossy(tail);
            let rw = sift_pdl_pg_parse_where(where_tail.as_ptr().cast())?;
            let d = &mut *d;
            d.where_sql = rw.0.cast();
            if rw.2 == 0 {
                syntax_error("a WHERE expression")?;
            }
            let mut wp: *const u8 = rw.1.cast();
            let skip_ws = |mut q: *const u8| -> *const u8 {
                while matches!(*q, b' ' | b'\t' | b'\n' | b'\r' | 0x0c | 0x0b) {
                    q = q.add(1);
                }
                q
            };
            wp = skip_ws(wp);
            let is_bypass = {
                let mut m = true;
                for (k, &b) in b"bypass".iter().enumerate() {
                    if *wp.add(k) != b {
                        m = false;
                        break;
                    }
                }
                m && (*wp.add(6)).is_ascii_whitespace()
            };
            if is_bypass {
                wp = skip_ws(wp.add(6));
                let id = sift_pdl_pg_ident_take(wp.cast(), c" \t\n\r\x0c\x0b".as_ptr().cast())?;
                wp = id.0.cast();
                let byp = id.1.cast::<c_char>();
                d.bypass = byp;
                if byp.is_null() || *byp == 0 {
                    syntax_error("a name")?;
                }
            }
            wp = skip_ws(wp);
            if *wp != 0 {
                syntax_error("the end of the declaration")?;
            }
        }
        Ok(d.cast())
    }
}
pub(crate) fn list_lookup_source_rs(index: &sift_abi::HostRel) -> Result<CListLookupSource, SiftError> {
    let val = list_lookup_option_ptr(index);
    let sc = sift_pdl_pg_col_schema(index.as_ptr().cast())?;
    let decl = if val.is_null() { ptr::null() } else { list_lookup_parse_rs(val, ptr::null())?.cast_const() };
    Ok(CListLookupSource { index: index.as_ptr(), base: index.as_ptr().cast(), schema: sc as *const CColSchema, decl })
}
pub(crate) fn walk_unsafe_predicate(node: Option<&sift_abi::PgNode>) -> bool {
    let Some(node) = node else { return false };
    let tag = sift_pdl_node_tag(node.as_ptr().cast());
    if tag == 1 {
        let mut o = [0u64; 4];
        sift_pdl_var(node.as_ptr().cast(), o.as_mut_ptr().cast());
        return o[0] != 1 || o[1] != 0 || (o[2] as i64) <= 0;
    }
    if tag == 3 || tag == 4 {
        return true;
    }
    sift_pdl_pg_expression_tree_walker(0, node.as_ptr().cast(), core::ptr::null_mut()).map(|a| a != 0).unwrap_or(true)
}
pub(crate) fn walk_where_value_atts(node: Option<&sift_abi::PgNode>, atts: &mut *mut sift_abi::PgBitmapset) -> bool {
    let Some(node) = node else { return false };
    let tag = sift_pdl_node_tag(node.as_ptr().cast());
    if tag == 6 {
        let mut o = [0u64; 3];
        sift_pdl_null_test(node.as_ptr().cast(), o.as_mut_ptr().cast());
        let mut inner = o[0] as *mut u8;
        while !inner.is_null() && sift_pdl_node_tag(inner.cast_const().cast()) == 5 {
            inner = sift_pdl_relabel(inner.cast_const().cast()).cast();
        }
        if o[1] == 0 && !inner.is_null() && sift_pdl_node_tag(inner.cast_const().cast()) == 1 {
            return false;
        }
    }
    if tag == 1 {
        let mut o = [0u64; 4];
        sift_pdl_var(node.as_ptr().cast(), o.as_mut_ptr().cast());
        if sift_pdl_pg_get_typlen(o[3]).is_ok_and(|len| len as i64 == -1) {
            if let Ok(nb) = bms_add_pg(*atts, o[2] as i32) {
                *atts = nb;
            }
        }
        return false;
    }
    sift_pdl_pg_expression_tree_walker(1, node.as_ptr().cast(), ptr::from_mut(atts).cast())
        .map(|a| a != 0)
        .unwrap_or(false)
}
pub(crate) fn walk_unverified_const_call(node: Option<&sift_abi::PgNode>) -> bool {
    let Some(node) = node else { return false };
    let tag = sift_pdl_node_tag(node.as_ptr().cast());
    if let Some((fid, args)) = extract_fid_args(node, tag)
        && fid >= 16384
    {
        let all_const = unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(args.cast()) }
            .all(|arg| sift_pdl_node_tag(arg) == 2);
        if all_const {
            return true;
        }
    }
    sift_pdl_pg_expression_tree_walker(2, node.as_ptr().cast(), core::ptr::null_mut()).map(|a| a != 0).unwrap_or(false)
}
pub(crate) fn mut_simplify_notnull_coalesce(node: Option<&sift_abi::PgNode>, lookup: *mut c_void) -> *mut c_void {
    let Some(node) = node else { return ptr::null_mut() };
    pg_call_val(|| {
        if sift_pdl_node_tag(node.as_ptr().cast()) == 9 {
            let mut o = [0u64; 3];
            sift_pdl_coalesce(node.as_ptr().cast(), o.as_mut_ptr().cast());
            let args = o[0] as *mut u8;
            let ctype = o[1];
            let ccoll = o[2];
            let natts = rel_natts(lookup.cast());
            let mut newargs = ptr::null_mut();
            for arg in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(args.cast()) } {
                let e = mut_simplify_notnull_coalesce(unsafe { arg.cast::<sift_abi::PgNode>().as_ref() }, lookup);
                let la = sift_pdl_pg_lappend(newargs, e)?;
                newargs = la;
                if sift_pdl_node_tag(e.cast()) == 1 {
                    let mut vo = [0u64; 4];
                    sift_pdl_var(e.cast(), vo.as_mut_ptr());
                    let att = vo[2] as i32;
                    if vo[0] == 1
                        && att >= 1
                        && att <= natts
                        && sift_pdl_not_null(lookup.cast(), (att - 1) as usize) != 0
                    {
                        break;
                    }
                }
            }
            if list_len(newargs.cast()) == 1 {
                let only = list_nth_ptr(newargs.cast(), 0);
                let et = sift_pdl_pg_expr_type(only.cast())?;
                let ec = sift_pdl_pg_expr_collation(only.cast())?;
                let em1 = sift_pdl_pg_expr_typmod(only.cast())?;
                let em2 = sift_pdl_pg_expr_typmod(node.as_ptr().cast())?;
                if et == ctype && ec == ccoll && em1 == em2 {
                    return Ok(only);
                }
                let rl = sift_pdl_pg_make_relabel_type(em2 as i64, only, ctype, ccoll)?;
                return Ok(rl);
            }
            let nc = sift_pdl_pg_make_coalesce(node.as_ptr().cast(), newargs)?;
            return Ok(nc);
        }
        let a = sift_pdl_pg_expression_tree_mutator(0, node.as_ptr().cast(), lookup)?;
        Ok(a)
    })
}
fn is_prepare_error(code: i32) -> bool {
    let cat = code & 0x0FFF;
    cat == PDL_ERR_CAT_SYNTAX
        || cat == PDL_ERR_CAT_DATA
        || cat == PDL_ERR_CAT_FEAT
        || cat == PDL_ERR_CAT_SCHEMA
        || cat == PDL_ERR_CAT_CATALOG
        || code == PDL_ERR_RAISE_EXC
}
/// `None` when the lookup cannot be prepared as it is written, which leaves it out.
pub(crate) fn prepared<T>(result: Result<T, SiftError>) -> Result<Option<T>, SiftError> {
    match result {
        Err(error) if is_prepare_error(error.sqlstate().0) => Ok(None),
        result => result.map(Some),
    }
}
pub(crate) fn list_lookup_predicate_rs(
    index: Option<&sift_abi::HostRel>,
    lookup: *mut c_void,
    text: *const c_char,
    qual_out: &mut *mut c_void,
) -> Result<bool, SiftError> {
    *qual_out = ptr::null_mut();
    if text.is_null() {
        return Ok(true);
    }
    let in_par = sift_pg_sys::pg::IsInParallelMode();
    let in_tx = (sift_pdl_maintenance_flags() & 128) != 0;
    if in_par || !in_tx {
        let a = sift_pdl_pg_try_prepare_where(
            index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
            lookup,
            text.cast(),
        )?;
        *qual_out = a.0;
        return Ok(a.1 != 0);
    }
    let qual = prepared(subxact(|| {
        sift_pdl_pg_prepare_where(index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(), lookup, text.cast(), 0)
    })?)?;
    *qual_out = qual.map_or(ptr::null_mut(), |qual| qual.0.cast());
    Ok(qual.is_some())
}
pub(super) fn journal_index_rs(idx: &sift_abi::HostRel, heap: u32) -> Result<bool, SiftError> {
    let raw = idx.as_ptr().cast();
    if rel_indrelid(raw) != heap
        || (rel_indflags(Some(idx)) & 1) == 0
        || sift_pdl_pg_index_ready(raw) == 0
        || sift_pdl_pg_col_is_index(raw)? == 0
        || sift_pdl_pg_col_track_on(raw)? == 0
        || sift_pdl_pg_meta_resolve_major(raw)? as u16 != PDL_FMT2_MAJOR
    {
        return Ok(false);
    }
    Ok(sift_pdl_pg_relation_get_index_predicate(raw)?.is_null())
}
pub(crate) fn list_lookup_journal_rs(idx: &sift_abi::HostRel, heap: u32) -> Result<bool, SiftError> {
    if !journal_index_rs(idx, heap)? {
        return Ok(false);
    }
    let jo = sift_pdl_pg_jrnl_on(idx.as_ptr().cast())?;
    Ok(jo != 0)
}
pub(crate) fn list_lookup_open_index_rs(oid: u32, ddl: bool) -> Result<(bool, *mut c_void), SiftError> {
    let rel = if ddl {
        sift_pdl_pg_try_index_open(u64::from(oid), PDL_ACCESS_SHARE_LOCK)?
    } else {
        let cl = sift_pdl_pg_conditional_lock_relation_oid(u64::from(oid), PDL_ACCESS_SHARE_LOCK)?;
        if cl == 0 {
            return Ok((false, ptr::null_mut()));
        }
        sift_pdl_pg_try_index_open(u64::from(oid), PDL_NO_LOCK)?
    };
    if rel.is_null() && !ddl {
        sift_pdl_pg_unlock_relation_oid(u64::from(oid), PDL_ACCESS_SHARE_LOCK)?;
    }
    Ok((true, rel.cast()))
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_scope_preagg_pdl_pg_lookup_ddl: sift_pg_base::FnTable<9> = sift_pg_base::FnTable([
    predicate::sift_list_lookup_format1 as *const (),
    predicate::sift_list_lookup_notnull_tautology as *const (),
    predicate::sift_list_lookup_open_index as *const (),
    predicate::sift_list_lookup_predicate as *const (),
    predicate::sift_list_lookup_simplify_notnull_coalesce as *const (),
    resolve::sift_list_lookup_option as *const (),
    resolve::sift_list_lookup_parse as *const (),
    resolve::sift_list_lookup_prepare_error as *const (),
    resolve::sift_list_lookup_source as *const (),
]);
