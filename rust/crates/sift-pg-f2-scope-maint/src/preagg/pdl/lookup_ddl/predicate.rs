use crate::preagg::pdl::lookup_ddl::*;
pub extern "C" fn sift_list_lookup_simplify_notnull_coalesce(
    lookup: &sift_abi::HostRel,
    expr: Option<&sift_abi::PgNode>,
) -> *mut sift_abi::PgNode {
    mut_simplify_notnull_coalesce(expr, lookup.as_ptr().cast()).cast()
}
pub extern "C" fn sift_list_lookup_notnull_tautology(
    lookup: &sift_abi::HostRel,
    clause: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>,
) -> bool {
    let Some(clause) = clause else { return false };
    let clause = clause.as_ptr().cast_const();
    if sift_pdl_node_tag(clause.cast()) != 6 {
        return false;
    }
    let mut o = [0u64; 3];
    sift_pdl_null_test(clause.cast(), o.as_mut_ptr().cast());
    let arg = o[0] as *const u8;
    if o[2] != 1 || o[1] != 0 || arg.is_null() || sift_pdl_node_tag(arg.cast()) != 1 {
        return false;
    }
    let mut vo = [0u64; 4];
    sift_pdl_var(arg.cast(), vo.as_mut_ptr().cast());
    let att = vo[2] as i32;
    vo[0] == 1
        && att >= 1
        && att <= rel_natts(lookup.as_ptr().cast())
        && sift_pdl_not_null(lookup.as_ptr().cast(), (att - 1) as usize) != 0
}
pub extern "C" fn sift_list_lookup_predicate(
    index: Option<&sift_abi::HostRel>,
    lookup: &sift_abi::HostRel,
    text: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>,
    qual: &mut *mut sift_abi::PgList,
) -> bool {
    pg_call_val(|| {
        let mut q = ptr::null_mut();
        let ok = list_lookup_predicate_rs(
            index,
            lookup.as_ptr().cast(),
            text.map_or(ptr::null(), |p| p.as_ptr().cast_const()),
            &mut q,
        )?;
        *qual = q.cast();
        Ok(ok)
    })
}
pub extern "C" fn sift_list_lookup_open_index(oid: u32, ddl: bool, index: &mut *mut sift_abi::HostRel) -> bool {
    pg_call_val(|| {
        let (ok, rel) = list_lookup_open_index_rs(oid, ddl)?;
        if ok {
            *index = rel.cast();
        }
        Ok(ok)
    })
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_list_lookup_resolved_close(r: *mut CPdlListLookupResolved, lock: c_int) => { pg_call(|| list_lookup_resolved_close_rs({ &mut *r }, lock as u64)); };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_list_lookup_resolve(source: &CListLookupSource, r: &mut CPdlListLookupResolved, ddl: bool, journals: *const u32,) -> c_int => { { pg_call_val(|| list_lookup_resolve_rs(&*source, &mut *r, ddl, journals.cast::<[u32; 2]>().as_ref())) } };
}
pub extern "C" fn sift_list_lookup_format1(index: &sift_abi::HostRel) {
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
