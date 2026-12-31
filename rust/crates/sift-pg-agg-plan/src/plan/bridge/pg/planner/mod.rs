pub(crate) use crate::guard::call_host;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::bridge::pg::planner_reads::SiftJoinParDsm;
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_abi::handles::SiftKeyStore;
use sift_abi::{HostMemCtx, HostRel, PgExplainState, PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{McxtRef, externs, pg_try_call, server};
use sift_pg_sys::pg as sys;
sift_pg_base::pg_status! {
    pub(crate) fn sift_pg_plan_hybrid_b_chunk(p_0: *mut PgNode, p_1: *mut PgNode, p_2: *mut PgNode, u_0: *mut u64);
    pub(crate) fn sift_pg_plan_hybrid_b_chunk_pages(p_0: *mut PgNode, p_1: *mut PgNode, p_2: *mut PgNode, u_0: *mut u64);
    pub(crate) fn sift_pg_plan_hybrid_b_emit(p_0: *mut PgNode, p_1: *mut PgNode, p_2: *mut PgNode);
    pub(crate) fn sift_pg_plan_agg_star_fit_raw_push(p_0: *mut PgNode, p_1: *mut PgNode, p_2: *mut PgNode, p_3: *mut PgNode, i_1: i64, u_0: *mut u64);
    pub(crate) fn sift_pg_plan_agg_star_fit_push(p_0: *mut PgNode, p_1: *mut PgNode, p_2: *mut PgNode, i_1: i64, u_0: *mut u64);
    pub(crate) fn sift_pg_plan_expression_tree_walker(p_0: *mut PgNode, p_1: *mut PgNode, u_0: *mut u64);
    pub(crate) fn sift_pg_plan_query_tree_walker(p_0: *mut PgNode, p_1: *mut PgNode, u_0: *mut u64);
    pub(crate) fn sift_pg_plan_agg_type_native(i_1: *mut i64, u_0: u64, u_1: *mut u64, u_2: *mut u64, u_3: *mut u64);
    pub(crate) fn sift_pg_plan_barrier_arrive_and_wait(p_0: *mut PgNode, u_0: u64);
    pub(crate) fn sift_pg_plan_barrier_attach(p_0: *mut PgNode, i_1: *mut i64);
    pub(crate) fn sift_pg_plan_barrier_detach(p_0: *mut PgNode);
    pub(crate) fn sift_pg_plan_conn_integer_type(u_0: u64, u_1: u64, u_2: *mut u64);
    pub(crate) fn sift_pg_plan_datum_get_uuidp(p_1: *mut *mut PgNode, u_0: u64);
    pub(crate) fn sift_pg_plan_distinct_numeric_wire(p_1: *mut *mut PgNode, u_0: u64, u_1: *mut u64);
    pub(crate) fn sift_pg_plan_expression_tree_mutator(p_0: *mut PgNode, p_2: *mut PgNode, u_0: *mut u64);
    pub(crate) fn sift_pg_plan_int_key_9_7(p_0: *mut PgNode, i_1: *mut i64, i_2: *mut i64, u_0: u64, u_1: u64, u_2: *mut u64);
    pub(crate) fn sift_pg_plan_keystore_find(p_0: *mut PgNode, p_1: *mut *mut PgNode, p_2: *mut *mut PgNode, i_1: i64, u_0: *mut u64, u_1: *mut u64, u_2: *mut u64, u_3: u64);
    pub(crate) fn sift_pg_plan_pg_detoast_datum(p_1: *mut *mut PgNode, u_0: u64, u_1: *mut u64);
    pub(crate) fn sift_pg_plan_pg_detoast_datum_packed(p_1: *mut *mut PgNode, p_2: *mut *mut PgNode, u_0: u64, u_1: *mut u64);
    pub(crate) fn sift_pg_plan_scope_relation(p_0: *mut PgNode, p_1: *mut PgNode, p_2: *mut PgNode, p_3: *mut *mut PgNode, i_1: i64, i_2: *mut i64, i_3: *mut i64);
    pub(crate) fn sift_pg_plan_sift_asof_next(p_0: *mut PgNode, p_1: *mut PgNode, p_2: *mut PgNode, u_0: *mut u64);
    pub(crate) fn sift_pg_plan_sift_asof_retain(p_0: *mut PgNode, p_1: *mut PgNode, u_0: u64);
    pub(crate) fn sift_pg_plan_sift_jpar_build_fn(p_0: *mut PgNode, p_1: *mut PgNode, u_0: u64, u_1: *mut u64);
    pub(crate) fn sift_pg_plan_sift_star_unmatched_fn(p_0: *mut PgNode, p_1: *mut PgNode, p_2: *mut PgNode, i_1: i64);
    pub(crate) fn sift_pg_plan_agg_agg_price(arg0: *mut PgNode, arg1: *mut *mut PgNode, value0: u64);
    pub(crate) fn sift_pg_plan_agg_doc_chain(arg0: *mut PgNode, arg1: *mut PgNode, arg2: *mut *mut PgNode, number1: *mut i64, value0: *mut u64);
    pub(crate) fn sift_pg_plan_agg_explain_heap_checks(arg0: *mut PgExplainState, arg1: *mut PgNode, value0: u64, value1: u64);
    pub(crate) fn sift_pg_plan_agg_numeric_nan(arg0: *mut PgNode, arg1: *mut *mut PgNode, arg2: *mut *mut PgNode, value0: u64, value1: u64, value2: *mut u64);
    pub(crate) fn sift_pg_plan_agg_part_prune_start_share(arg0: *mut PgNode, number1: i64, value0: *mut u64);
    pub(crate) fn sift_pg_plan_agg_rows_source_scan_price(arg0: *mut PgNode, value0: *mut u64, value1: *mut u64, value2: u64);
    pub(crate) fn sift_pg_plan_agg_scope_add_dim_filter(arg0: *mut PgNode, arg1: *mut PgNode, number1: i64, value0: *mut u64, value1: u64, value2: u64, value3: u64);
    pub(crate) fn sift_pg_plan_agg_scope_plan_route_share(arg0: *mut PgNode, value0: *mut u64);
    pub(crate) fn sift_pg_plan_agg_scope_runtime_stable_expr(arg0: *mut PgNode, arg1: *mut PgNode, number1: *mut i64, value0: u64, value1: *mut u64);
    pub(crate) fn sift_pg_plan_agg_scope_scalar_dim(arg0: *mut PgNode, arg1: *mut PgNode, number1: *mut i64, value0: *mut u64);
    pub(crate) fn sift_pg_plan_agg_source_open(arg0: *mut PgNode, arg1: *mut PgNode, arg2: *mut PgNode, arg3: *mut PgNode, arg4: *mut PgNode, arg5: *mut *mut PgNode, arg6: *mut *mut PgNode, value0: *mut u64);
    pub(crate) fn sift_pg_plan_agg_spec_of_source(arg0: *mut PgNode, arg1: *mut PgNode, arg2: *mut PgNode, number1: i64, number2: i64, value0: u64);
    pub(crate) fn sift_pg_plan_agg_text_cost(arg0: *mut PgNode, value0: *mut u64, value1: *mut u64);
    pub(crate) fn sift_pg_plan_agg_top_attno_of(arg0: *mut PgNode, arg1: *mut PgNode, number1: *mut i64);
    pub(crate) fn sift_pg_plan_agg_unnest_array_rte(arg0: *mut PgNode, arg1: *mut PgNode, arg2: *mut PgNode, number1: *mut i64, value0: *mut u64);
    pub(crate) fn sift_pg_plan_arm_mask(arg0: *mut PgNode, arg1: *mut PgNode, arg2: *mut PgNode, arg3: *mut PgNode, number1: i64, value0: *mut u64);
    pub(crate) fn sift_pg_plan_check_stack_depth(arg0: *mut PgNode, arg1: *mut PgNode, value0: *mut u64);
    pub(crate) fn sift_pg_plan_consume(arg0: *mut PgNode, arg1: *mut PgNode, arg2: *mut PgNode, number1: i64, value0: u64);
    pub(crate) fn sift_pg_plan_contain_volatile_functions(arg0: *mut PgNode, value0: *mut u64);
    pub(crate) fn sift_pg_plan_cte_discover_scans(arg0: *mut PgNode, arg1: *mut PgNode);
    pub(crate) fn sift_pg_plan_cte_plan_cte_alternative(arg0: *mut PgNode, arg1: *mut sift_pg_sys::pg::Query, arg2: *mut PgNode, arg3: *mut PgNode, arg4: *mut PgNode, arg5: *mut PgNode, arg6: *mut PgNode, arg8: *mut PgNode, arg9: *mut PgNode, value0: *mut u64);
    pub(crate) fn sift_pg_plan_cte_plan_dimension_alternative(arg0: *mut PgNode, arg1: *mut sift_pg_sys::pg::Query, arg2: *mut PgNode, arg3: *mut PgNode, arg4: *mut PgNode, arg5: *mut PgNode, arg7: *mut PgNode, arg8: *mut PgNode, value0: *mut u64);
    pub(crate) fn sift_pg_plan_cte_plan_lateral_share_alternative(arg0: *mut PgNode, arg1: *mut sift_pg_sys::pg::Query, arg2: *mut PgNode, arg3: *mut PgNode, arg4: *mut PgNode, arg5: *mut PgNode, arg6: *mut PgNode, arg7: *mut PgNode, arg9: *mut PgNode, value0: *mut u64);
    pub(crate) fn sift_pg_plan_cte_plan_plain_in(arg0: *mut PgNode, arg1: *mut sift_pg_sys::pg::Query, arg2: *mut PgNode, arg3: *mut PgNode, arg4: *mut PgNode, arg6: *mut PgNode, value0: *mut u64, value1: u64);
    pub(crate) fn sift_pg_plan_cte_plan_root(arg0: *mut PgNode, arg1: *mut sift_pg_sys::pg::Query, value0: *mut u64);
    pub(crate) fn sift_pg_plan_cte_plan_union_buckets_alternative(arg0: *mut PgNode, arg1: *mut sift_pg_sys::pg::Query, arg3: *mut PgNode, value0: *mut u64);
    pub(crate) fn sift_pg_plan_cte_scan_memo_table(value0: *mut u64);
    pub(crate) fn sift_pg_plan_date_to_ts(number0: i64, number1: *mut i64, number2: *mut i64, value0: *mut u64);
    pub(crate) fn sift_pg_plan_datum_get_cstring(value0: *mut u64);
    pub(crate) fn sift_pg_plan_datum_get_float8(value0: *mut u64, value1: *mut u64);
    pub(crate) fn sift_pg_plan_datum_get_interval_p(number1: *mut i64, number2: *mut i64, number3: *mut i64, value0: u64, value1: *mut u64);
    pub(crate) fn sift_pg_plan_datum_get_timestamp(number0: *mut i64, number1: *mut i64, number2: i64, number3: i64, value0: u64, value1: u64, value2: u64, value3: u64);
    pub(crate) fn sift_pg_plan_deparse_expression(arg0: *mut PgNode, arg1: *mut PgExplainState, arg2: *mut sift_pg_sys::pg::PlanState, arg4: *mut PgNode, value0: *mut u64);
    pub(crate) fn sift_pg_plan_direct_function_call1(arg0: *mut PgNode, arg1: *mut PgNode, value0: u64);
    pub(crate) fn sift_pg_plan_expression_tree_walker_23_1(arg0: *mut PgNode, arg1: *mut PgNode, value0: *mut u64);
    pub(crate) fn sift_pg_plan_get_element_type_25_3(arg0: *mut PgNode, arg1: *mut *mut PgNode, arg2: *mut *mut PgNode, number1: *mut i64, number2: *mut i64, value0: *mut u64, value1: *mut u64);
    pub(crate) fn sift_pg_plan_get_negator(value0: *mut u64);
    pub(crate) fn sift_pg_plan_get_tle_by_resno(arg0: *mut PgNode, number1: i64, value0: *mut u64);
    pub(crate) fn sift_pg_plan_json_build_object_swap(arg0: *mut PgNode);
    pub(crate) fn sift_pg_plan_limit(value0: *mut u64);
    pub(crate) fn sift_pg_plan_list_make5(arg0: *mut *mut PgNode, number1: i64, number2: i64, number3: i64, value0: u64);
    pub(crate) fn sift_pg_plan_lookup_type_cache(value0: *mut u64);
    pub(crate) fn sift_pg_plan_make_node(arg0: *mut PgNode, arg1: *mut *mut PgNode);
    pub(crate) fn sift_pg_plan_may_union(arg0: *mut PgNode, arg1: *mut PgNode, value0: *mut u64);
    pub(crate) fn sift_pg_plan_memory_context_alloc(arg0: *mut PgNode, arg1: *mut PgNode, number1: *mut i64, value0: u64, value1: *mut u64);
    pub(crate) fn sift_pg_plan_memory_context_alloc_zero(arg0: *mut PgNode, arg1: *mut *mut PgNode);
    pub(crate) fn sift_pg_plan_memory_context_switch_to_24_1(arg0: *mut sift_pg_sys::pg::EState, arg1: *mut PgNode, arg2: *mut PgNode);
    pub(crate) fn sift_pg_plan_prepare_sort_support_ordering(value0: u64, value1: u64, value2: *mut u64);
    pub(crate) fn sift_pg_plan_psprintf(arg0: *mut sift_abi::HostRel, arg2: *mut c_char, value0: *mut u64);
    pub(crate) fn sift_pg_plan_rs_own(arg0: *mut PgNode, arg1: *mut PgNode, arg3: *mut PgNode, value0: *mut u64);
    pub(crate) fn sift_pg_plan_scan_key_entry_initialize(arg0: *mut PgNode, number1: i64, value0: u64, value1: u64, value2: u64);
    pub(crate) fn sift_pg_plan_shm_register_before_exit();
    pub(crate) fn sift_pg_plan_sift_damage_other_data(arg0: *mut PgNode, number1: i64, value0: u64, value1: u64, value2: *mut u64);
    pub(crate) fn sift_pg_plan_sift_plan_count();
    pub(crate) fn sift_pg_plan_spill_get(arg0: *mut PgNode, arg1: *mut PgNode, arg2: *mut PgNode, arg3: *mut PgNode, arg4: *mut PgNode, value0: *mut u64);
    pub(crate) fn sift_pg_plan_spill_put(arg0: *mut PgNode, arg1: *mut PgNode, value0: u64, value1: u64, value2: u64);
    pub(crate) fn sift_pg_plan_strip_disable_cost(arg0: *mut PgNode, value0: *mut u64);
    pub(crate) fn sift_pg_plan_text_datum_get_cstring(value0: *mut u64);
    pub(crate) fn sift_pg_plan_text_datum_get_cstring_7_0(arg0: *mut *mut PgNode, value0: u64);
    pub(crate) fn sift_pg_plan_xtime_bound(number1: *mut i64, number2: *mut i64, number3: *mut i64, value0: u64, value1: u64, value2: u64);
}
pub(crate) fn hash_part(part: &mut [u64; 3], seed: u64) -> Result<(), SiftError> {
    part[0] = unsafe { sift_pg_sys::pg::hash_bytes_extended(part.as_ptr().cast(), 16, seed) };
    Ok(())
}
pub(crate) fn copy_object(n: PgRef<'_, sys::Node>) -> Result<*mut PgNode, SiftError> {
    unsafe { pg_try_call(|| server::copyObjectImpl(n.as_ptr().cast())) }
}
pub(crate) fn get_commutator(op: u32) -> Result<u32, SiftError> {
    unsafe { pg_try_call(|| server::get_commutator(op)) }
}
pub(crate) fn get_op_opfamily_strategy(op: u32, opf: u32) -> Result<i32, SiftError> {
    unsafe { pg_try_call(|| externs::get_op_opfamily_strategy(op, opf)) }
}
pub(crate) fn hash_destroy(ht: PgRef<'_, sys::HTAB>) {
    unsafe { externs::hash_destroy(ht.as_ptr().cast()) }
}
pub(crate) fn mem_allocset_create(parent: McxtRef<'_>, name: &CStr) -> Result<*mut HostMemCtx, SiftError> {
    unsafe {
        pg_try_call(|| crate::hooks::sift_mem_allocset_create_export(parent.as_ptr().cast(), name.as_ptr()).cast())
    }
}
pub(crate) fn scope_specs(rel: &HostRel) -> Result<*mut PgNode, SiftError> {
    unsafe { pg_try_call(|| crate::plan::pb::exports::sift_scope_specs(rel.as_ptr().cast()).cast()) }
}
pub(crate) fn lappend_str(list: PgListRef<'_, sys::Node>, s: &CStr) -> Result<*mut PgList, SiftError> {
    unsafe {
        pg_try_call(|| {
            let dup = externs::MemoryContextStrdup(externs::CurrentMemoryContext, s.as_ptr());
            server::lappend(list.as_ptr().cast(), sift_pg_agg_exec::abi::pg_sys::makeString(dup).cast()).cast()
        })
    }
}
pub(crate) fn keystore_close(vs: PgRef<'_, SiftKeyStore>) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| sift_pg_col::ks_catalog::sift_keystore_close(vs.as_ptr())) }
}
pub(crate) fn keystore_refresh(vs: PgRef<'_, SiftKeyStore>) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| sift_pg_col::ks_catalog::sift_keystore_refresh(vs.as_ptr())) }
}
pub(crate) fn keystore_find_code(vs: PgRef<'_, SiftKeyStore>, s: &[u8]) -> Result<i64, SiftError> {
    unsafe {
        pg_try_call(|| sift_pg_col::ks_catalog::sift_keystore_find_code(vs.as_ptr(), s.as_ptr().cast(), s.len() as u32))
    }
}
pub(crate) fn keystore_string(vs: PgRef<'_, SiftKeyStore>, code: u32) -> Result<(*const c_char, u32), SiftError> {
    unsafe {
        pg_try_call(|| {
            let mut len = 0u32;
            let p = sift_pg_col::ks_catalog::sift_keystore_string(vs.as_ptr(), code, &raw mut len);
            (p, len)
        })
    }
}
pub(crate) fn keystore_need(keys: PgListRef<'_, sys::Node>, rel: &HostRel, att: i16) -> Result<*mut PgList, SiftError> {
    unsafe { pg_try_call(|| sift_pg_col::ks_catalog::sift_keystore_need(keys.as_ptr().cast(), rel, att)) }
}
pub(crate) fn pg_try<T>(f: impl FnOnce() -> T) -> Result<T, SiftError> {
    unsafe { pg_try_call(f) }
}
pub(crate) fn detoast_packed(d: u64) -> Result<(*mut PgNode, *mut PgNode, u32), SiftError> {
    let (mut p1, mut p2, mut len) = (core::ptr::null_mut(), core::ptr::null_mut(), 0u64);
    call_host(|e| unsafe { sift_pg_plan_pg_detoast_datum_packed(&raw mut p1, &raw mut p2, d, &raw mut len, e) })?;
    Ok((p1, p2, len as u32))
}
pub(crate) fn jpar_build_fn(
    f: PgRef<'_, sys::Node>,
    arg: PgRef<'_, sys::Node>,
    shared: bool,
) -> Result<bool, SiftError> {
    let mut ok = 0u64;
    call_host(|e| unsafe {
        sift_pg_plan_sift_jpar_build_fn(f.as_ptr().cast(), arg.as_ptr().cast(), u64::from(shared), &raw mut ok, e)
    })?;
    Ok(ok != 0)
}
pub(crate) fn barrier_detach(dsm: PgRef<'_, SiftJoinParDsm>) -> Result<(), SiftError> {
    call_host(|e| unsafe { sift_pg_plan_barrier_detach(dsm.as_ptr().cast(), e) })
}
pub(crate) fn keystore_find(
    rel: &HostRel,
    att: i16,
    find_store: bool,
) -> Result<(*mut PgNode, *mut PgNode, u32, u32, u32), SiftError> {
    let (mut p1, mut p2, mut u0, mut u1, mut u2) = (core::ptr::null_mut(), core::ptr::null_mut(), 0, 0, 0);
    call_host(|e| unsafe {
        sift_pg_plan_keystore_find(
            rel.as_ptr().cast(),
            &raw mut p1,
            &raw mut p2,
            i64::from(att),
            &raw mut u0,
            &raw mut u1,
            &raw mut u2,
            u64::from(find_store),
            e,
        )
    })?;
    Ok((p1, p2, u0 as u32, u1 as u32, u2 as u32))
}
pub(crate) fn date_to_ts(n0: i64, mut mode: u64) -> Result<(i64, i64, u64), SiftError> {
    let (mut n1, mut n2) = (0, 0);
    call_host(|e| unsafe { sift_pg_plan_date_to_ts(n0, &raw mut n1, &raw mut n2, &raw mut mode, e) })?;
    Ok((n1, n2, mode))
}
pub(crate) fn text_datum_get_cstring(mut datum: u64) -> Result<*mut c_char, SiftError> {
    call_host(|e| unsafe { sift_pg_plan_text_datum_get_cstring(&raw mut datum, e) })?;
    Ok(crate::pg::u64_ptr(datum))
}
pub(crate) fn datum_get_interval(v: u64) -> Result<Option<(i32, i32, i64)>, SiftError> {
    let (mut m, mut d, mut t, mut ok) = (0, 0, 0, 0);
    call_host(|e| unsafe { sift_pg_plan_datum_get_interval_p(&raw mut m, &raw mut d, &raw mut t, v, &raw mut ok, e) })?;
    Ok((ok != 0).then_some((m as i32, d as i32, t)))
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn datum_get_timestamp(
    mut n0: i64,
    mut n1: i64,
    n2: i64,
    n3: i64,
    v0: u64,
    v1: u64,
    v2: u64,
    v3: u64,
) -> Result<(i64, i64), SiftError> {
    call_host(|e| unsafe { sift_pg_plan_datum_get_timestamp(&raw mut n0, &raw mut n1, n2, n3, v0, v1, v2, v3, e) })?;
    Ok((n0, n1))
}
pub(crate) fn agg_rows_source_scan_price(p: &CAggPlan, mut v0: u64, v2: u64) -> Result<(f64, f64), SiftError> {
    let mut v1 = 0;
    call_host(|e| unsafe {
        sift_pg_plan_agg_rows_source_scan_price(ptr::from_ref(p).cast_mut().cast(), &raw mut v0, &raw mut v1, v2, e)
    })?;
    Ok((f64::from_bits(v0), f64::from_bits(v1)))
}
pub(crate) fn json_build_object_swap(parse: PgRef<'_, sys::Query>) -> Result<(), SiftError> {
    call_host(|e| unsafe { sift_pg_plan_json_build_object_swap(parse.as_ptr().cast(), e) })
}
pub(crate) fn expr_tree_walker_23_1<T>(n: PgRef<'_, sys::Node>, ctx: &mut T) -> Result<bool, SiftError> {
    let mut out = 0;
    call_host(|e| unsafe {
        sift_pg_plan_expression_tree_walker_23_1(n.as_ptr().cast(), ptr::from_mut(ctx).cast(), &raw mut out, e)
    })?;
    Ok(out != 0)
}
pub(crate) fn agg_scope_scalar_dim(p: &CAggPlan, n: PgRef<'_, sys::Node>) -> Result<(i64, u64), SiftError> {
    let (mut d, mut kind) = (0, 0);
    call_host(|e| unsafe {
        sift_pg_plan_agg_scope_scalar_dim(
            ptr::from_ref(p).cast_mut().cast(),
            n.as_ptr().cast(),
            &raw mut d,
            &raw mut kind,
            e,
        )
    })?;
    Ok((d, kind))
}
