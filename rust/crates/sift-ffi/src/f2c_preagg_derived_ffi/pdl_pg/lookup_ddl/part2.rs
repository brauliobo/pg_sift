//! Split submodule of `pdl_pg::lookup_ddl`.

use super::*;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_simplify_notnull_coalesce(
    lookup: *mut c_void,
    expr: *mut c_void,
) -> *mut c_void {
    mut_simplify_notnull_coalesce(expr, lookup)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_notnull_tautology(
    lookup: *mut c_void,
    clause: *const c_void,
) -> bool {
    if clause.is_null() || qb(0, clause, ptr::null(), 0) != 6 {
        return false;
    }
    let mut o = [0u64; 3];
    qb(0, clause, o.as_mut_ptr().cast(), 4);
    let arg = o[0] as *const c_void;
    if o[2] != 1 || o[1] != 0 || arg.is_null() || qb(0, arg, ptr::null(), 0) != 1 {
        return false;
    }
    let mut vo = [0u64; 4];
    qb(0, arg, vo.as_mut_ptr().cast(), 1);
    let att = vo[2] as i32;
    vo[0] == 1
        && att >= 1
        && att <= rel_natts(lookup)
        && qa(0, lookup, (att - 1) as usize as *const c_void, 24) != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_predicate(
    index: *mut c_void,
    lookup: *mut c_void,
    text: *const c_char,
    qual: *mut *mut c_void,
) -> bool {
    pg_call_val(|| {
        let mut q = ptr::null_mut();
        let ok = list_lookup_predicate_rs(index, lookup, text, &mut q)?;
        unsafe { *qual = q };
        Ok(ok)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_journal(idx: *mut c_void, heap: u32) -> bool {
    pg_call_val(|| list_lookup_journal_rs(idx, heap))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_open_index(
    oid: u32,
    ddl: bool,
    index: *mut *mut c_void,
) -> bool {
    pg_call_val(|| {
        let (ok, rel) = list_lookup_open_index_rs(oid, ddl)?;
        if ok {
            unsafe { *index = rel };
        }
        Ok(ok)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_resolved_close(
    r: *mut CPdlListLookupResolved,
    lock: c_int,
) {
    pg_call(|| list_lookup_resolved_close_rs(unsafe { &mut *r }, lock as u64));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_resolve(
    source: *const CListLookupSource,
    r: *mut CPdlListLookupResolved,
    ddl: bool,
    journals: *const u32,
) -> c_int {
    pg_call_val(|| list_lookup_resolve_rs(unsafe { &*source }, unsafe { &mut *r }, ddl, journals))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_raw_index_expr(
    index: *mut c_void,
    att: i16,
) -> *mut c_void {
    pg_call_val(|| {
        let a = call_b(1, &[index], &[], &[4, i64::from(att)])?;
        Ok(a.p[1])
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_format1(index: *mut c_void) {
    if !list_lookup_option_ptr(index).is_null() {
        pg_call(|| {
            ereport_err(
                PDL_ERR_FEATURE_NOT_SUPPORTED,
                "list_lookup requires Format 2",
                None,
                Some("Use a Format 2 index for list_lookup."),
            )
        });
    }
}
