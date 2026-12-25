//! Pure-Rust port of `src/host_pg/f2_lookup_pg_ddl.c`:
//! list_lookup option parsing, SQL WHERE scanner, CoalesceExpr simplification,
//! predicate safety walkers, journal discovery, and catalog resolution.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;

use super::*;
use crate::f2c_preagg_derived_ffi::preagg_api::abi::{CColDef, CColSchema, CListLookupSource};

mod part1;
#[allow(unused_imports)]
pub use self::part1::*;
mod part2;
#[allow(unused_imports)]
pub use self::part2::*;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CListLookupDecl {
    list_path: *const c_char,
    fk: *const c_char,
    schema: [*const c_char; 2],
    relation: [*const c_char; 2],
    entity_pk: *const c_char,
    entity_attr: *const c_char,
    lk_attr: *const c_char,
    key: [*const c_char; 2],
    raw: [*const c_char; 2],
    out: [*const c_char; 2],
    where_str: *const c_char,
    bypass: *const c_char,
}
pub(super) const _: () = assert!(size_of::<CListLookupDecl>() == 136);
pub(super) const _: () = assert!(core::mem::offset_of!(CListLookupDecl, where_str) == 120);
pub(super) const _: () = assert!(core::mem::offset_of!(CListLookupDecl, bypass) == 128);

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct CSchemaLeafMeta {
    att_name: *const c_char,
    path: *const c_char,
    parent: c_int,
    lane: u8,
    derived: bool,
    pad: [u8; 2],
}
pub(super) const _: () = assert!(size_of::<CSchemaLeafMeta>() == 24);

pub(crate) fn list_lookup_option_ptr(index: *const c_void) -> *const c_char {
    if rel_am(index) == qa(1, ptr::null(), ptr::null(), 1) as u32 {
        let opts = rel_options(index).cast::<CPdlPreaggIndexOptions>();
        if opts.is_null() {
            return ptr::null();
        }
        return opt_str_at(opts.cast(), unsafe { (*opts).list_lookup });
    }
    let mut isc = SiftPdlArgs::default();
    isc.i[0] = 0;
    isc.i[1] = 17;
    isc.p[0] = index.cast_mut();
    if leaf_b(2, &mut isc).is_err() || isc.u[0] == 0 {
        return ptr::null();
    }
    let mut co = SiftPdlArgs::default();
    co.i[0] = 0;
    co.i[1] = 27;
    co.p[0] = index.cast_mut();
    if leaf_b(2, &mut co).is_err() || co.u[0] == 0 {
        return ptr::null();
    }
    let opts = co.u[0] as *const c_void;
    // `SiftColOptions.list_lookup` offset: check via `sift_list_lookup_option` — wait: let's read offset safely via C if needed,
    // actually let's check `SiftColOptions` offset! We'll probe it or read via leaf_b_query.
    let off = qb(1, opts, ptr::null(), 18) as c_int;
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
    pg_call(|| {
        crate::guard::host_try(|eb| unsafe {
            crate::r3_f2_pc_ffi::lookup_decl_cache_ffi::sift_rs_lookup_is_bypass_suffix(
                p, &mut ok, eb,
            )
        })
    });
    ok
}

pub(crate) fn list_lookup_parse_rs(
    p: *const c_char,
    unnest: *const c_char,
) -> Result<*mut c_void, SiftError> {
    let d = palloc_pg(size_of::<CListLookupDecl>(), true)?.cast::<CListLookupDecl>();
    let mut where_tail: *mut c_char = ptr::null_mut();
    let mut expected: *const c_char = ptr::null();
    let mut rc = 0i32;
    crate::guard::host_try(|eb| unsafe {
        crate::r3_f2_pc_ffi::lookup_decl_cache_ffi::sift_rs_lookup_decl_parse(
            p,
            unnest,
            d.cast(),
            &mut where_tail,
            &mut expected,
            &mut rc,
            eb,
        )
    })?;
    if rc == 1 {
        ereport_err(
            PDL_ERR_INVALID_PARAM,
            unsafe { cstr_to_str(expected) },
            None,
            None,
        )?;
    }
    if rc != 0 {
        syntax_error(unsafe { cstr_to_str(expected) })?;
    }
    if !where_tail.is_null() {
        let rw = call_b(1, &[where_tail.cast()], &[], &[0])?;
        unsafe { (*d).where_str = rw.p[1].cast() };
        if rw.u[0] == 0 {
            syntax_error("a WHERE expression")?;
        }
        let mut wp: *const u8 = rw.p[2].cast();
        let skip_ws = |mut q: *const u8| -> *const u8 {
            unsafe {
                while matches!(*q, b' ' | b'\t' | b'\n' | b'\r' | 0x0c | 0x0b) {
                    q = q.add(1);
                }
            }
            q
        };
        wp = skip_ws(wp);
        let is_bypass = unsafe {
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
            wp = skip_ws(unsafe { wp.add(6) });
            let id = call_b(
                2,
                &[
                    wp.cast_mut().cast(),
                    ptr::null_mut(),
                    c" \t\n\r\x0c\x0b".as_ptr().cast_mut().cast(),
                ],
                &[],
                &[0, 25],
            )?;
            wp = id.p[0].cast();
            let byp = id.p[1].cast::<c_char>();
            unsafe { (*d).bypass = byp };
            if byp.is_null() || unsafe { *byp == 0 } {
                syntax_error("a name")?;
            }
        }
        wp = skip_ws(wp);
        if unsafe { *wp != 0 } {
            syntax_error("the end of the declaration")?;
        }
    }
    Ok(d.cast())
}

pub(crate) fn list_lookup_source_rs(index: *mut c_void) -> Result<CListLookupSource, SiftError> {
    let val = list_lookup_option_ptr(index);
    let sc = call_b(2, &[index], &[], &[0, 26])?;
    let decl = if val.is_null() {
        ptr::null()
    } else {
        list_lookup_parse_rs(val, ptr::null())?.cast_const()
    };
    Ok(CListLookupSource {
        index,
        base: index,
        schema: sc.u[0] as *const CColSchema,
        decl,
    })
}

pub(crate) fn walk_unsafe_predicate(node: *mut c_void, _arg: *mut c_void) -> bool {
    if node.is_null() {
        return false;
    }
    let tag = qb(0, node, ptr::null(), 0);
    if tag == 1 {
        let mut o = [0u64; 4];
        qb(0, node, o.as_mut_ptr().cast(), 1);
        return o[0] != 1 || o[1] != 0 || (o[2] as i64) <= 0;
    }
    if tag == 3 || tag == 4 {
        return true;
    }
    let mut a = SiftPdlArgs::default();
    a.i[0] = 2;
    a.i[1] = 0;
    a.p[0] = node;
    leaf_b(1, &mut a).map(|()| a.u[0] != 0).unwrap_or(true)
}

pub(crate) fn walk_where_value_atts(node: *mut c_void, arg: *mut c_void) -> bool {
    if node.is_null() {
        return false;
    }
    let tag = qb(0, node, ptr::null(), 0);
    if tag == 6 {
        let mut o = [0u64; 3];
        qb(0, node, o.as_mut_ptr().cast(), 4);
        let mut inner = o[0] as *mut c_void;
        while !inner.is_null() && qb(0, inner, ptr::null(), 0) == 5 {
            inner = qb(0, inner, ptr::null(), 3) as *mut c_void;
        }
        if o[1] == 0 && !inner.is_null() && qb(0, inner, ptr::null(), 0) == 1 {
            return false;
        }
    }
    if tag == 1 {
        let mut o = [0u64; 4];
        qb(0, node, o.as_mut_ptr().cast(), 1);
        let mut tl = SiftPdlArgs::default();
        tl.i[0] = 5;
        tl.i[1] = 4;
        tl.u[0] = o[3];
        if leaf_b(1, &mut tl).is_ok() && (tl.u[0] as i64) == -1 {
            let atts_p = arg.cast::<*mut c_void>();
            if let Ok(nb) = bms_add_pg(unsafe { *atts_p }, o[2] as i32) {
                unsafe { *atts_p = nb };
            }
        }
        return false;
    }
    let mut a = SiftPdlArgs::default();
    a.i[0] = 2;
    a.i[1] = 1;
    a.p[0] = node;
    a.p[1] = arg;
    leaf_b(1, &mut a).map(|()| a.u[0] != 0).unwrap_or(false)
}

pub(crate) fn walk_unverified_const_call(node: *mut c_void, _arg: *mut c_void) -> bool {
    if node.is_null() {
        return false;
    }
    let tag = qb(0, node, ptr::null(), 0);
    if let Some((fid, args)) = extract_fid_args(node, tag)
        && fid >= 16384
    {
        let mut all_const = true;
        for i in 0..list_len(args) {
            if qb(0, list_nth_ptr(args, i), ptr::null(), 0) != 2 {
                all_const = false;
                break;
            }
        }
        if all_const {
            return true;
        }
    }
    let mut a = SiftPdlArgs::default();
    a.i[0] = 2;
    a.i[1] = 2;
    a.p[0] = node;
    leaf_b(1, &mut a).map(|()| a.u[0] != 0).unwrap_or(false)
}

pub(crate) fn mut_simplify_notnull_coalesce(node: *mut c_void, lookup: *mut c_void) -> *mut c_void {
    if node.is_null() {
        return ptr::null_mut();
    }
    pg_call_val(|| {
        if qb(0, node, ptr::null(), 0) == 9 {
            let mut o = [0u64; 3];
            qb(0, node, o.as_mut_ptr().cast(), 7);
            let args = o[0] as *mut c_void;
            let ctype = o[1];
            let ccoll = o[2];
            let natts = rel_natts(lookup);
            let mut newargs = ptr::null_mut();
            for i in 0..list_len(args) {
                let e = mut_simplify_notnull_coalesce(list_nth_ptr(args, i), lookup);
                let la = call_c(7, &[newargs, e], &[], &[6, 2])?;
                newargs = la.u[0] as *mut c_void;
                if qb(0, e, ptr::null(), 0) == 1 {
                    let mut vo = [0u64; 4];
                    qb(0, e, vo.as_mut_ptr().cast(), 1);
                    let att = vo[2] as i32;
                    if vo[0] == 1
                        && att >= 1
                        && att <= natts
                        && qa(0, lookup, (att - 1) as usize as *const c_void, 24) != 0
                    {
                        break;
                    }
                }
            }
            if list_len(newargs) == 1 {
                let only = list_nth_ptr(newargs, 0);
                let et = call_b(1, &[only], &[], &[3, 2])?;
                let ec = call_b(1, &[only], &[], &[3, 3])?;
                let em1 = call_b(1, &[only], &[], &[3, 4])?;
                let em2 = call_b(1, &[node], &[], &[3, 4])?;
                if et.u[0] == ctype && ec.u[0] == ccoll && em1.u[0] == em2.u[0] {
                    return Ok(only);
                }
                let rl = call_b(1, &[only], &[ctype, ccoll], &[3, 5, em2.u[0] as i64])?;
                return Ok(rl.u[0] as *mut c_void);
            }
            let nc = call_b(1, &[node, newargs], &[], &[3, 6])?;
            return Ok(nc.p[2]);
        }
        let a = call_b(1, &[node, lookup], &[1], &[2, 0])?;
        Ok(a.p[2])
    })
}

#[repr(C)]
pub(super) struct OwnerPredSubCtx {
    kind: i32,
    index: *mut c_void,
    lookup: *mut c_void,
    text: *const c_char,
    qual: *mut c_void,
}

pub(crate) fn subxact_owner_predicate(arg: *mut c_void) {
    pg_call(|| {
        let p = unsafe { &mut *arg.cast::<OwnerPredSubCtx>() };
        let a = call_b(1, &[p.index, p.lookup, p.text.cast_mut().cast()], &[], &[1])?;
        p.qual = a.p[3];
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
    index: *mut c_void,
    lookup: *mut c_void,
    text: *const c_char,
    qual_out: &mut *mut c_void,
) -> Result<bool, SiftError> {
    *qual_out = ptr::null_mut();
    if text.is_null() {
        return Ok(true);
    }
    let in_par = qa(1, ptr::null(), ptr::null(), 9) != 0;
    let in_tx = (qa(1, ptr::null(), ptr::null(), 21) & 128) != 0;
    if in_par || !in_tx {
        let a = call_b(1, &[index, lookup, text.cast_mut().cast()], &[], &[6])?;
        *qual_out = a.p[3];
        return Ok(a.u[0] != 0);
    }
    let mut ctx = OwnerPredSubCtx {
        kind: 5,
        index,
        lookup,
        text,
        qual: ptr::null_mut(),
    };
    let sx = call_a(6, &[(&raw mut ctx).cast()], &[], &[11])?;
    let e = sx.p[0];
    if e.is_null() {
        *qual_out = ctx.qual;
        return Ok(true);
    }
    let code = qa(2, e, ptr::null(), 13) as i32;
    if !list_lookup_prepare_error_rs(code) {
        let ra = call_a(2, &[e], &[], &[9])?;
    }
    let fe = call_a(2, &[e], &[], &[12])?;
    Ok(false)
}

pub(super) fn journal_index_rs(idx: *mut c_void, heap: u32) -> Result<bool, SiftError> {
    if rel_indrelid(idx) != heap || (rel_indflags(idx) & 1) == 0 {
        return Ok(false);
    }
    for sub in [22i64, 17, 19] {
        let a = call_b(2, &[idx], &[], &[0, sub])?;
        if a.u[0] == 0 {
            return Ok(false);
        }
    }
    let mj = call_b(2, &[idx], &[], &[0, 23])?;
    if mj.u[0] as u16 != PDL_FMT2_MAJOR {
        return Ok(false);
    }
    let pr = call_a(5, &[idx], &[], &[8])?;
    Ok(pr.u[0] == 0)
}

pub(crate) fn list_lookup_journal_rs(idx: *mut c_void, heap: u32) -> Result<bool, SiftError> {
    if !journal_index_rs(idx, heap)? {
        return Ok(false);
    }
    let jo = call_b(2, &[idx], &[], &[0, 11])?;
    Ok(jo.u[0] != 0)
}

pub(crate) fn list_lookup_open_index_rs(
    oid: u32,
    ddl: bool,
) -> Result<(bool, *mut c_void), SiftError> {
    let rel = if ddl {
        rel_open_op(7, oid, PDL_ACCESS_SHARE_LOCK, false)?
    } else {
        let cl = call_a(3, &[], &[u64::from(oid), PDL_ACCESS_SHARE_LOCK], &[10])?;
        if cl.u[0] == 0 {
            return Ok((false, ptr::null_mut()));
        }
        rel_open_op(7, oid, PDL_NO_LOCK, false)?
    };
    if rel.is_null() && !ddl {
        let ul = call_a(3, &[], &[u64::from(oid), PDL_ACCESS_SHARE_LOCK], &[11])?;
    }
    Ok((true, rel))
}
