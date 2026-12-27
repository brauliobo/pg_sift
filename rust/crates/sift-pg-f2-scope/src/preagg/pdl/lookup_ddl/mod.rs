use crate::f2::preagg::api::abi::{CColSchema, CListLookupSource};
use crate::preagg::pdl::*;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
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
pub(crate) fn list_lookup_option_ptr(index: *const c_void) -> *const c_char {
    if rel_am(index) == sift_pdl_preagg_am() {
        let opts = rel_options(index).cast::<CPdlPreaggIndexOptions>();
        if opts.is_null() {
            return ptr::null();
        }
        return opt_str_at(opts.cast(), unsafe { (*opts).list_lookup });
    }
    let Ok(isc) = sift_pdl_pg_col_is_index(index.cast_mut()) else {
        return ptr::null();
    };
    if isc == 0 {
        return ptr::null();
    }
    let Ok(co) = sift_pdl_pg_col_options(index.cast_mut()) else {
        return ptr::null();
    };
    if co == 0 {
        return ptr::null();
    }
    let opts = co as *const c_void;
    let off = sift_pdl_list_lookup(opts);
    opt_str_at(opts, off)
}
pub(super) fn syntax_error(expected: &str) -> Result<(), SiftError> {
    ereport_err(
        PDL_ERR_SYNTAX,
        &format!("invalid list_lookup declaration: expected {expected}"),
        None,
        None,
    )
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_is_bypass_suffix(p: *const c_char) -> bool {
    let mut ok = false;
    pg_call(|| unsafe { crate::host::sift_rs_lookup_is_bypass_suffix(p, &mut ok) });
    ok
}
pub(crate) fn list_lookup_parse_rs(
    p: *const c_char,
    unnest: *const c_char,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let d = palloc_pg(size_of::<CListLookupDecl>(), true)?.cast::<CListLookupDecl>();
        let (mut where_tail, mut expected, mut rc) = (ptr::null_mut(), ptr::null(), 0i32);
        crate::host::sift_rs_lookup_decl_parse(
            p,
            unnest,
            d,
            &mut where_tail,
            &mut expected,
            &mut rc,
        )?;
        if rc == 1 {
            ereport_err(PDL_ERR_INVALID_PARAM, cstr_to_str(expected), None, None)?;
        }
        if rc != 0 {
            syntax_error(cstr_to_str(expected))?;
        }
        if !where_tail.is_null() {
            let rw = sift_pdl_pg_parse_where(where_tail.cast())?;
            (*d).where_sql = rw.0.cast();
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
                let id = sift_pdl_pg_ident_take(
                    wp.cast_mut().cast(),
                    c" \t\n\r\x0c\x0b".as_ptr().cast_mut().cast(),
                )?;
                wp = id.0.cast();
                let byp = id.1.cast::<c_char>();
                (*d).bypass = byp;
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
pub(crate) fn list_lookup_source_rs(
    index: *mut sift_abi::HostRel,
) -> Result<CListLookupSource, SiftError> {
    let val = list_lookup_option_ptr(index.cast());
    let sc = sift_pdl_pg_col_schema(index.cast())?;
    let decl = if val.is_null() {
        ptr::null()
    } else {
        list_lookup_parse_rs(val, ptr::null())?.cast_const()
    };
    Ok(CListLookupSource {
        index,
        base: index.cast(),
        schema: sc as *const CColSchema,
        decl,
    })
}
pub(crate) fn walk_unsafe_predicate(node: *mut c_void, _arg: *mut c_void) -> bool {
    if node.is_null() {
        return false;
    }
    let tag = sift_pdl_node_tag(node);
    if tag == 1 {
        let mut o = [0u64; 4];
        sift_pdl_var(node, o.as_mut_ptr().cast());
        return o[0] != 1 || o[1] != 0 || (o[2] as i64) <= 0;
    }
    if tag == 3 || tag == 4 {
        return true;
    }
    sift_pdl_pg_expression_tree_walker(0, node, core::ptr::null_mut())
        .map(|a| a != 0)
        .unwrap_or(true)
}
pub(crate) fn walk_where_value_atts(node: *mut c_void, arg: *mut c_void) -> bool {
    unsafe {
        if node.is_null() {
            return false;
        }
        let tag = sift_pdl_node_tag(node);
        if tag == 6 {
            let mut o = [0u64; 3];
            sift_pdl_null_test(node, o.as_mut_ptr().cast());
            let mut inner = o[0] as *mut c_void;
            while !inner.is_null() && sift_pdl_node_tag(inner) == 5 {
                inner = sift_pdl_relabel(inner);
            }
            if o[1] == 0 && !inner.is_null() && sift_pdl_node_tag(inner) == 1 {
                return false;
            }
        }
        if tag == 1 {
            let mut o = [0u64; 4];
            sift_pdl_var(node, o.as_mut_ptr().cast());
            if sift_pdl_pg_get_typlen(o[3]).is_ok_and(|len| len as i64 == -1) {
                let atts_p = arg.cast::<*mut sift_abi::PgBitmapset>();
                if let Ok(nb) = bms_add_pg(*atts_p, o[2] as i32) {
                    *atts_p = nb;
                }
            }
            return false;
        }
        sift_pdl_pg_expression_tree_walker(1, node, arg)
            .map(|a| a != 0)
            .unwrap_or(false)
    }
}
pub(crate) fn walk_unverified_const_call(node: *mut c_void, _arg: *mut c_void) -> bool {
    if node.is_null() {
        return false;
    }
    let tag = sift_pdl_node_tag(node);
    if let Some((fid, args)) = extract_fid_args(node, tag)
        && fid >= 16384
    {
        let mut all_const = true;
        for i in 0..list_len(args.cast()) {
            if sift_pdl_node_tag(list_nth_ptr(args.cast(), i)) != 2 {
                all_const = false;
                break;
            }
        }
        if all_const {
            return true;
        }
    }
    sift_pdl_pg_expression_tree_walker(2, node, core::ptr::null_mut())
        .map(|a| a != 0)
        .unwrap_or(false)
}
pub(crate) fn mut_simplify_notnull_coalesce(node: *mut c_void, lookup: *mut c_void) -> *mut c_void {
    if node.is_null() {
        return ptr::null_mut();
    }
    pg_call_val(|| {
        if sift_pdl_node_tag(node) == 9 {
            let mut o = [0u64; 3];
            sift_pdl_coalesce(node, o.as_mut_ptr().cast());
            let args = o[0] as *mut c_void;
            let ctype = o[1];
            let ccoll = o[2];
            let natts = rel_natts(lookup);
            let mut newargs = ptr::null_mut();
            for i in 0..list_len(args.cast()) {
                let e = mut_simplify_notnull_coalesce(list_nth_ptr(args.cast(), i), lookup);
                let la = sift_pdl_pg_lappend(newargs, e)?;
                newargs = la;
                if sift_pdl_node_tag(e) == 1 {
                    let mut vo = [0u64; 4];
                    sift_pdl_var(e, vo.as_mut_ptr().cast());
                    let att = vo[2] as i32;
                    if vo[0] == 1
                        && att >= 1
                        && att <= natts
                        && sift_pdl_not_null(lookup, (att - 1) as usize) != 0
                    {
                        break;
                    }
                }
            }
            if list_len(newargs.cast()) == 1 {
                let only = list_nth_ptr(newargs.cast(), 0);
                let et = sift_pdl_pg_expr_type(only)?;
                let ec = sift_pdl_pg_expr_collation(only)?;
                let em1 = sift_pdl_pg_expr_typmod(only)?;
                let em2 = sift_pdl_pg_expr_typmod(node)?;
                if et == ctype && ec == ccoll && em1 == em2 {
                    return Ok(only);
                }
                let rl = sift_pdl_pg_make_relabel_type(em2 as i64, only, ctype, ccoll)?;
                return Ok(rl);
            }
            let nc = sift_pdl_pg_make_coalesce(node, newargs)?;
            return Ok(nc);
        }
        let a = sift_pdl_pg_expression_tree_mutator(0, node, lookup)?;
        Ok(a)
    })
}
#[repr(C)]
pub(crate) struct OwnerPredSubCtx {
    kind: i32,
    index: *mut sift_abi::HostRel,
    lookup: *mut c_void,
    text: *const c_char,
    qual: *mut c_void,
}
pub(crate) fn subxact_owner_predicate(arg: *mut OwnerPredSubCtx) {
    pg_call(|| {
        let p = unsafe { &mut *arg };
        let a = sift_pdl_pg_prepare_where(p.index.cast(), p.lookup, p.text.cast_mut().cast(), 0)?;
        p.qual = a.0;
        Ok(())
    });
}
pub(crate) fn list_lookup_prepare_error_rs(code: i32) -> bool {
    let cat = code & 0x0FFF;
    cat == PDL_ERR_CAT_SYNTAX
        || cat == PDL_ERR_CAT_DATA
        || cat == PDL_ERR_CAT_FEAT
        || cat == PDL_ERR_CAT_SCHEMA
        || cat == PDL_ERR_CAT_CATALOG
        || code == PDL_ERR_RAISE_EXC
}
pub(crate) fn list_lookup_predicate_rs(
    index: *mut sift_abi::HostRel,
    lookup: *mut c_void,
    text: *const c_char,
    qual_out: &mut *mut c_void,
) -> Result<bool, SiftError> {
    *qual_out = ptr::null_mut();
    if text.is_null() {
        return Ok(true);
    }
    let in_par = sift_pdl_parallel_mode() != 0;
    let in_tx = (sift_pdl_maintenance_flags() & 128) != 0;
    if in_par || !in_tx {
        let a = sift_pdl_pg_try_prepare_where(index.cast(), lookup, text.cast_mut().cast())?;
        *qual_out = a.0;
        return Ok(a.1 != 0);
    }
    let mut ctx = OwnerPredSubCtx {
        kind: 5,
        index,
        lookup,
        text,
        qual: ptr::null_mut(),
    };
    let e = run_subxact(&mut ctx)?;
    if e.is_null() {
        *qual_out = ctx.qual;
        return Ok(true);
    }
    let code = sift_pdl_error_code(e);
    if !list_lookup_prepare_error_rs(code) {
        sift_pdl_pg_error_rethrow(e)?;
    }
    sift_pdl_pg_free_error_data(e)?;
    Ok(false)
}
pub(super) fn journal_index_rs(idx: *mut sift_abi::HostRel, heap: u32) -> Result<bool, SiftError> {
    if rel_indrelid(idx.cast()) != heap || (rel_indflags(idx.cast()) & 1) == 0 {
        return Ok(false);
    }
    let ok22 = sift_pdl_pg_index_ready(idx.cast());
    if ok22 == 0 {
        return Ok(false);
    }
    let ok17 = sift_pdl_pg_col_is_index(idx.cast())?;
    if ok17 == 0 {
        return Ok(false);
    }
    let ok19 = sift_pdl_pg_col_track_on(idx.cast())?;
    if ok19 == 0 {
        return Ok(false);
    }
    let mj = sift_pdl_pg_meta_resolve_major(idx.cast())?;
    if mj as u16 != PDL_FMT2_MAJOR {
        return Ok(false);
    }
    let pr = sift_pdl_pg_relation_get_index_predicate(idx.cast())?;
    Ok(pr.is_null())
}
pub(crate) fn list_lookup_journal_rs(
    idx: *mut sift_abi::HostRel,
    heap: u32,
) -> Result<bool, SiftError> {
    if !journal_index_rs(idx, heap)? {
        return Ok(false);
    }
    let jo = sift_pdl_pg_jrnl_on(idx.cast())?;
    Ok(jo != 0)
}
pub(crate) fn list_lookup_open_index_rs(
    oid: u32,
    ddl: bool,
) -> Result<(bool, *mut c_void), SiftError> {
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
    Ok((true, rel))
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_scope_preagg_pdl_pg_lookup_ddl: sift_pg_base::FnTable<9> =
    sift_pg_base::FnTable([
        predicate::sift_list_lookup_format1 as *const ::core::ffi::c_void,
        predicate::sift_list_lookup_notnull_tautology as *const ::core::ffi::c_void,
        predicate::sift_list_lookup_open_index as *const ::core::ffi::c_void,
        predicate::sift_list_lookup_predicate as *const ::core::ffi::c_void,
        predicate::sift_list_lookup_simplify_notnull_coalesce as *const ::core::ffi::c_void,
        resolve::sift_list_lookup_option as *const ::core::ffi::c_void,
        resolve::sift_list_lookup_parse as *const ::core::ffi::c_void,
        resolve::sift_list_lookup_prepare_error as *const ::core::ffi::c_void,
        resolve::sift_list_lookup_source as *const ::core::ffi::c_void,
    ]);
