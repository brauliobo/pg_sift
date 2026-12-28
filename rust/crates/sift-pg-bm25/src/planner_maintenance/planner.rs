use crate::entry::misc_api::sift_estimate_cached_src;
use crate::eval_api::{CSiftEstimate, CSiftQuerySrc};
use crate::index_access::host::system::bm25a_ereport_try;
use crate::planner_maintenance::pg_syms::{
    ACCESS_SHARE_LOCK, GetDefaultOpClass, add_partial_path, add_path, clamp_row_est,
    clauselist_selectivity, contain_leaked_vars, contain_subplans, contain_var_clause,
    contain_volatile_functions, deconstruct_array, estimate_array_length, estimate_num_groups,
    exprType, extract_actual_clauses, get_commutator, get_element_type, get_negator,
    get_op_opfamily_strategy, get_opclass_family, get_opfamily_member, get_rel_name,
    get_tablespace_page_costs, index_close, index_open, lappend, list_copy, makeTargetEntry,
    palloc0, pg_detoast_datum_packed, pg_try, pull_varnos, restriction_is_securely_promotable,
    sift_attr_datum, sift_relid_is_sift_table, tlist_member,
};
use crate::planner_maintenance::plan::ast::{
    BTEQUAL_STRAT, BTREE_AM_OID, NT_CONST, list_len, list_nth, node_inspect,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::sys::pg_layout;
#[derive(Default)]
pub(super) struct Strategy {
    pub valid: bool,
    pub negated: bool,
    pub strategy: i64,
}
pub(super) fn strategy(operator: u64, datatype: u64) -> Result<Strategy, SiftError> {
    let mut result: Strategy = Default::default();
    pg_try(|| unsafe {
        let oc = GetDefaultOpClass(datatype as u32, BTREE_AM_OID);
        result.valid = oc != 0;
        if result.valid {
            let fam = get_opclass_family(oc);
            let st = get_op_opfamily_strategy(operator as u32, fam);
            let neg = if st == 0 {
                get_negator(operator as u32)
            } else {
                0
            };
            result.strategy = i64::from(st);
            result.negated = neg != 0 && get_op_opfamily_strategy(neg, fam) == BTEQUAL_STRAT;
        }
    })?;
    Ok(result)
}
pg_function!(element_type(oid: u64) -> u64 => u64::from(get_element_type(oid as u32)));
pg_function!(attr_value(oid: u64, datum: u64) -> i64 => sift_attr_datum(oid as u32, datum as usize));
pub(super) struct AttrSet {
    pub has_null: bool,
    pub count: i64,
    pub values: *mut c_void,
}
pub(super) fn attr_set(datum: u64) -> Result<AttrSet, SiftError> {
    pg_try(|| {
        let (mut set, mut any_null) = (ptr::null_mut(), false);
        AttrSet {
            count: i64::from(crate::index_access::doc::sift_attr_array_set(
                datum,
                65536,
                &mut set,
                &mut any_null,
            )),
            values: set.cast(),
            has_null: any_null,
        }
    })
}
pg_function!(volatile(node: *mut sift_abi::PgNode) -> bool => contain_volatile_functions(node));
pg_function!(family_member(family: u64, lhs: u64, rhs: u64, strategy: i64) -> u64 =>
    u64::from(get_opfamily_member(family as u32, lhs as u32, rhs as u32, strategy as i16)));
pg_function!(commutator(oid: u64) -> u64 => u64::from(get_commutator(oid as u32)));
pg_function!(opfamily(datatype: u64, am: u64) -> u64 =>
    u64::from(get_opclass_family(GetDefaultOpClass(datatype as u32, am as u32))));
pg_function!(op_strategy(oid: u64, family: u64) -> i64 =>
    i64::from(get_op_opfamily_strategy(oid as u32, family as u32)));
pg_function!(selectivity(root: *mut sift_abi::HostPlannerInfo, clauses: *mut sift_abi::PgList, relid: u64) -> f64 =>
    clauselist_selectivity(root, clauses, relid as c_int, pg_layout().join_inner, ptr::null_mut()));
pg_function!(array_length(root: *mut sift_abi::HostPlannerInfo, expr: *mut sift_abi::PgNode) -> f64 => estimate_array_length(root, expr));
pg_function!(promotable(clause: *mut sift_abi::PgNode, rel: *mut sift_abi::HostRelOptInfo) -> bool =>
    restriction_is_securely_promotable(clause.cast(), rel));
pg_function!(safe serves(index: u64, oid: u64) -> bool =>
    crate::index_access::funcs::sift_index_serves(index as u32, oid as u32));
pg_function!(has_vars(node: *mut sift_abi::PgNode) -> bool => contain_var_clause(node) || contain_volatile_functions(node));
pg_function!(expr_type(node: *mut sift_abi::PgNode) -> u64 => u64::from(exprType(node)));
pg_function!(leaked_vars(node: *mut sift_abi::PgNode) -> bool => contain_leaked_vars(node));
pg_function!(unsafe_clause(node: *mut sift_abi::PgNode) -> bool =>
    contain_var_clause(node) || contain_volatile_functions(node) || contain_subplans(node));
pg_function!(varnos(root: *mut sift_abi::HostPlannerInfo, node: *mut sift_abi::PgNode) -> *mut sift_abi::PgBitmapset => pull_varnos(root, node));
pg_function!(volatile_or_subplan(node: *mut sift_abi::PgNode) -> bool =>
    contain_volatile_functions(node) || contain_subplans(node));
#[derive(Default)]
pub(super) struct EstimateSrc {
    pub valid: bool,
    pub terms: f64,
    pub range_terms: f64,
    pub postings: f64,
    pub random_cost: f64,
    pub seq_cost: u64,
    pub docs: u64,
}
pub(super) fn estimate_src(
    queries: *mut sift_abi::PgList,
    index: u64,
    tablespace: u64,
) -> Result<EstimateSrc, SiftError> {
    let mut result: EstimateSrc = Default::default();
    let nq = list_len(queries);
    let idx_oid = index as u32;
    let spc_oid = tablespace as u32;
    let srcs: *mut CSiftQuerySrc =
        pg_try(|| unsafe { palloc0(nq.max(1) * size_of::<CSiftQuerySrc>()).cast() })?;
    let mut ok = true;
    for i in 0..nq {
        let raw = list_nth(queries, i);
        let arg = pg_try(|| unsafe { crate::bm25::sift_strip_relabel(raw) })?;
        let ni = node_inspect(arg);
        if ni.tag != NT_CONST || ni.is_null {
            ok = false;
            break;
        }
        let val = ni.value as usize;
        let is_arr = pg_try(|| unsafe { get_element_type(exprType(arg)) != 0 })?;
        if is_arr {
            let cnt = pg_try(|| unsafe {
                let arr = pg_detoast_datum_packed((val as *mut u8).cast());
                let mut el = ptr::null_mut();
                let mut nl = ptr::null_mut();
                let mut n: c_int = 0;
                deconstruct_array(
                    arr.cast(),
                    25,
                    -1,
                    false,
                    b'i' as c_char,
                    &mut el,
                    &mut nl,
                    &mut n,
                );
                let texts =
                    palloc0((n.max(1) as usize) * size_of::<*mut c_void>()).cast::<*mut c_void>();
                let mut nt: c_int = 0;
                for j in 0..(n.max(0) as usize) {
                    if !*nl.add(j) {
                        *texts.add(nt as usize) =
                            pg_detoast_datum_packed(((*el.add(j)) as *mut u8).cast());
                        nt += 1;
                    }
                }
                *srcs.add(i) = CSiftQuerySrc {
                    texts: texts.cast(),
                    ntexts: nt,
                    any: true,
                };
                nt
            })?;
            if cnt == 0 {
                ok = false;
                break;
            }
        } else {
            pg_try(|| unsafe {
                let texts = palloc0(size_of::<*mut c_void>()).cast::<*mut c_void>();
                *texts = pg_detoast_datum_packed((val as *mut u8).cast());
                *srcs.add(i) = CSiftQuerySrc {
                    texts: texts.cast(),
                    ntexts: 1,
                    any: false,
                };
            })?;
        }
    }
    result.valid = ok;
    if ok {
        pg_try(|| unsafe {
            let mut est = CSiftEstimate::default();
            let (mut rc, mut sc) = (0.0f64, 0.0f64);
            let idx = index_open(idx_oid, ACCESS_SHARE_LOCK);
            sift_estimate_cached_src(idx, srcs, nq as c_int, &mut est);
            index_close(idx, ACCESS_SHARE_LOCK);
            get_tablespace_page_costs(spc_oid, &mut rc, &mut sc);
            result.seq_cost = (sc * 1e6) as u64;
            result.docs = (est.docs * 1e6) as u64;
            result.terms = est.terms;
            result.range_terms = est.range_terms;
            result.postings = est.postings;
            result.random_cost = rc;
            result.valid = true;
        })?;
    }
    Ok(result)
}
pub(super) fn any_array(queries: *mut sift_abi::PgList) -> Result<bool, SiftError> {
    let n = list_len(queries);
    let mut any = false;
    for i in 0..n {
        let q = list_nth(queries, i);
        let elem = pg_try(|| unsafe { get_element_type(exprType(q)) })?;
        if elem != 0 {
            any = true;
            break;
        }
    }
    Ok(any)
}
pub(super) struct CorpusStats {
    pub valid: bool,
    pub docs: u64,
    pub length: u64,
    pub bytes: u64,
}
pub(super) fn corpus_stats(oid: u64) -> Result<CorpusStats, SiftError> {
    pg_try(|| unsafe {
        let idx = index_open(oid as u32, ACCESS_SHARE_LOCK);
        let (mut nd, mut dl, mut sb) = (0u64, 0u64, 0u64);
        let ok = crate::bm25::sift_dir_corpus_stats(idx, &mut nd, &mut dl, &mut sb);
        index_close(idx, ACCESS_SHARE_LOCK);
        CorpusStats {
            docs: nd,
            length: dl,
            bytes: sb,
            valid: ok,
        }
    })
}
pub(super) fn divisor(workers: i64) -> Result<f64, SiftError> {
    pg_try(|| crate::bm25::sift_par_divisor(workers as c_int))
}
pub(super) fn add_plan(
    rel: *mut sift_abi::HostRelOptInfo,
    path: *mut sift_abi::PgNode,
    partial: bool,
) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        if partial {
            add_partial_path(rel, path.cast());
        } else {
            add_path(rel.cast(), path.cast());
        }
    })
}
pg_function!(groups(root: *mut sift_abi::HostPlannerInfo, exprs: *mut sift_abi::PgList, rows: f64) -> f64 =>
    clamp_row_est(estimate_num_groups(root.cast(), exprs.cast(), rows, ptr::null_mut(), ptr::null_mut())));
pg_function!(actual_clauses(clauses: *mut sift_abi::PgList) -> *mut sift_abi::PgList => extract_actual_clauses(clauses, false));
pg_function!(safe sift_table(oid: u64) -> bool => sift_relid_is_sift_table(oid as u32));
pub(super) fn append_target(
    targets: *mut sift_abi::PgList,
    expr: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgList, SiftError> {
    pg_try(|| unsafe {
        let len = list_len(targets);
        if tlist_member(expr.cast(), targets).is_null() {
            lappend(
                list_copy(targets),
                makeTargetEntry(expr.cast(), (len + 1) as i16, ptr::null_mut(), true).cast(),
            )
        } else {
            targets
        }
    })
}
pub(super) fn score_error(relid: u64, kind: i64) -> Result<(), SiftError> {
    if kind == 0 {
        return unsafe {
            host_status!(bm25a_ereport_try, 1, c"sift.score() is not available in the RETURNING of MERGE".as_ptr(), ptr::null(), c"Select the score in a subquery or a WITH query of the statement, and change the rows it returns by key.".as_ptr())
        };
    } else if kind == 1 {
        return unsafe {
            host_status!(
                bm25a_ereport_try,
                1,
                c"sift.max_score() is not available through a partitioned table".as_ptr(),
                ptr::null(),
                c"Call it on one partition, or use sift.score().".as_ptr()
            )
        };
    }
    let relid = relid as u32;
    let rname = pg_try(|| unsafe { get_rel_name(relid) })?;
    let name_s = crate::planner_maintenance::sql_workers::rel_name_or(rname, "(unknown)");
    let msg = std::ffi::CString::new(format!(
        "sift.max_score() is not available on \"{name_s}\" while row-level security or a security barrier view applies"
    ))
    .unwrap_or_default();
    unsafe {
        host_status!(
            bm25a_ereport_try,
            1,
            msg.as_ptr(),
            c"It is the best score of all the matches, the rows that the policy hides included."
                .as_ptr(),
            c"Use sift.score(), which is that of a row the role may see.".as_ptr()
        )
    }
}
pub(super) fn touches_sift(root: *mut sift_abi::HostPlannerInfo) -> Result<bool, SiftError> {
    pg_try(|| crate::bm25::sift_query_touches_sift(root))
}
pg_function!(publish_fallback(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo) -> () =>
    crate::index_access::fallback::sift_fallback_publish(root, rel));
pg_function!(finish_tlist(plan: *mut sift_abi::PgNode) -> () => crate::bm25::sift_agg_window_finish_tlist(plan.cast()));
