//! Split submodule of `pdl_pg::lookup_ddl`.

use crate::preagg::pdl::lookup_ddl::*;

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
    if clause.is_null() || sift_pdl_node_tag(clause) != 6 {
        return false;
    }
    let mut o = [0u64; 3];
    sift_pdl_null_test(clause, o.as_mut_ptr().cast());
    let arg = o[0] as *const c_void;
    if o[2] != 1 || o[1] != 0 || arg.is_null() || sift_pdl_node_tag(arg) != 1 {
        return false;
    }
    let mut vo = [0u64; 4];
    sift_pdl_var(arg, vo.as_mut_ptr().cast());
    let att = vo[2] as i32;
    vo[0] == 1
        && att >= 1
        && att <= rel_natts(lookup)
        && sift_pdl_not_null(lookup, (att - 1) as usize) != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_predicate(
    index: *mut sift_abi::HostRel,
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
pub unsafe extern "C" fn sift_list_lookup_open_index(
    oid: u32,
    ddl: bool,
    index: *mut *mut sift_abi::HostRel,
) -> bool {
    pg_call_val(|| {
        let (ok, rel) = list_lookup_open_index_rs(oid, ddl)?;
        if ok {
            unsafe { *index = rel.cast() };
        }
        Ok(ok)
    })
}

pub(crate) unsafe fn sift_list_lookup_resolved_close(r: *mut CPdlListLookupResolved, lock: c_int) {
    pg_call(|| list_lookup_resolved_close_rs(unsafe { &mut *r }, lock as u64));
}

pub(crate) unsafe fn sift_list_lookup_resolve(
    source: *const CListLookupSource,
    r: *mut CPdlListLookupResolved,
    ddl: bool,
    journals: *const u32,
) -> c_int {
    pg_call_val(|| list_lookup_resolve_rs(unsafe { &*source }, unsafe { &mut *r }, ddl, journals))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_format1(index: *mut sift_abi::HostRel) {
    if !list_lookup_option_ptr(index.cast()).is_null() {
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
