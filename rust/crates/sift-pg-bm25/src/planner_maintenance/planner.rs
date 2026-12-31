use crate::dispatch::pg_pfree;
use crate::entry::misc_api::sift_estimate_cached_src;
use crate::eval_api::{CSiftEstimate, CSiftQuerySrc};
use crate::guard::opt_slice;
use crate::planner_maintenance::pg_syms::{
    add_partial_path, add_path, bm25a_relid_is_sift_table, clamp_row_est, clauselist_selectivity, contain_leaked_vars,
    contain_subplans, contain_var_clause, contain_volatile_functions, deconstruct_array, estimate_array_length,
    estimate_num_groups, exprType, extract_actual_clauses, get_commutator, get_element_type, get_negator,
    get_op_opfamily_strategy, get_opclass_family, get_opfamily_member, get_rel_name, lappend, list_copy,
    makeTargetEntry, pg_detoast_datum_packed, pg_try, pull_varnos, restriction_is_securely_promotable, sift_attr_datum,
    tlist_member,
};
use crate::planner_maintenance::plan::ast::{BTEQUAL_STRAT, BTREE_AM_OID, NT_CONST, list_iter, list_len, node_inspect};
use core::ffi::{c_char, c_int};
use core::ptr;
pub(super) use sift_bm25::planner_maintenance_planner_records::{CorpusStats, EstimateSrc, Strategy};
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, OpenRel, PgError, SqlState};
use sift_pg_base::sys::pg_layout;
use sift_pg_sys::pg::{GetDefaultOpClass, get_tablespace_page_costs};
pub(super) fn strategy(operator: u64, datatype: u64) -> Result<Strategy, SiftError> {
    let mut result: Strategy = Default::default();
    pg_try(|| unsafe {
        let oc = GetDefaultOpClass(datatype as u32, BTREE_AM_OID);
        result.valid = oc != 0;
        if result.valid {
            let fam = get_opclass_family(oc);
            let st = get_op_opfamily_strategy(operator as u32, fam);
            let neg = if st == 0 { get_negator(operator as u32) } else { 0 };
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
    pub values: Vec<i64>,
}
pub(super) fn attr_set(datum: u64) -> Result<Option<AttrSet>, SiftError> {
    let (count, set, has_null) = pg_try(|| {
        let (mut set, mut any_null) = (ptr::null_mut(), false);
        let count = crate::index_access::doc::sift_attr_array_set(datum, 65536, &mut set, &mut any_null);
        (count, set, any_null)
    })?;
    if count < 0 {
        return Ok(None);
    }
    // SAFETY: `sift_attr_array_set` palloc'd `count` `i64` values when `count > 0` (or null when 0).
    let values = unsafe {
        let out = opt_slice(set, count as usize).to_vec();
        if !set.is_null() {
            pg_pfree(set);
        }
        out
    };
    Ok(Some(AttrSet { has_null, values }))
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
pub(super) fn estimate_src(
    queries: *mut sift_abi::PgList,
    index: u64,
    tablespace: u64,
) -> Result<EstimateSrc, SiftError> {
    let mut query_vecs: Vec<(Vec<*mut sift_abi::handles::Varlena>, bool)> = Vec::with_capacity(list_len(queries));
    for raw in list_iter(queries) {
        let arg = pg_try(|| unsafe { crate::bm25::sift_strip_relabel(raw) })?;
        let ni = node_inspect(arg);
        if ni.tag != NT_CONST || ni.is_null {
            return Ok(EstimateSrc::default());
        }
        let val = ni.value as usize;
        let is_arr = pg_try(|| unsafe { get_element_type(exprType(arg)) != 0 })?;
        let mut texts = Vec::new();
        if is_arr {
            let (el, nl, n) = pg_try(|| unsafe {
                let arr = pg_detoast_datum_packed((val as *mut u8).cast());
                let (mut el, mut nl, mut n) = (ptr::null_mut(), ptr::null_mut(), 0i32);
                deconstruct_array(arr.cast(), 25, -1, false, b'i' as c_char, &mut el, &mut nl, &mut n);
                (el, nl, n.max(0) as usize)
            })?;
            // SAFETY: `deconstruct_array` populated `n` elements and null flags.
            let (elems, nulls) = unsafe { (opt_slice(el, n), opt_slice(nl, n)) };
            for (&elem, &is_null) in elems.iter().zip(nulls) {
                if !is_null {
                    // SAFETY: each non-null element is a text datum.
                    texts.push(pg_try(|| unsafe { pg_detoast_datum_packed((elem as *mut u8).cast()).cast() })?);
                }
            }
            if texts.is_empty() {
                return Ok(EstimateSrc::default());
            }
        } else {
            // SAFETY: `val` is a non-null text datum.
            texts.push(pg_try(|| unsafe { pg_detoast_datum_packed((val as *mut u8).cast()).cast() })?);
        }
        query_vecs.push((texts, is_arr));
    }
    let srcs: Vec<CSiftQuerySrc> = query_vecs
        .iter_mut()
        .map(|(ts, any)| CSiftQuerySrc { texts: ts.as_mut_ptr(), ntexts: ts.len() as c_int, any: *any })
        .collect();
    let idx = OpenRel::<sift_pg_base::pg::IndexRel>::open(index as u32, LockMode::ACCESS_SHARE)?;
    // SAFETY: `idx` is open and `srcs` points to live detoasted texts in `query_vecs`.
    let (est, random_cost, sc) = pg_try(|| unsafe {
        let (mut est, mut rc, mut sc) = (CSiftEstimate::default(), 0.0f64, 0.0f64);
        sift_estimate_cached_src(idx.as_ptr(), srcs.as_ptr().cast_mut(), srcs.len() as c_int, &mut est);
        get_tablespace_page_costs(tablespace as u32, &mut rc, &mut sc);
        (est, rc, sc)
    })?;
    Ok(EstimateSrc {
        valid: true,
        seq_cost: (sc * 1e6) as u64,
        docs: (est.docs * 1e6) as u64,
        terms: est.terms,
        range_terms: est.range_terms,
        postings: est.postings,
        random_cost,
    })
}
pub(super) fn any_array(queries: *mut sift_abi::PgList) -> Result<bool, SiftError> {
    for q in list_iter(queries) {
        if pg_try(|| unsafe { get_element_type(exprType(q)) })? != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(super) fn corpus_stats(oid: u64) -> Result<CorpusStats, SiftError> {
    let idx = OpenRel::<sift_pg_base::pg::IndexRel>::open(oid as u32, LockMode::ACCESS_SHARE)?;
    // SAFETY: `idx` is open for the duration of the call.
    pg_try(|| unsafe {
        let (mut nd, mut dl, mut sb) = (0u64, 0u64, 0u64);
        let ok = crate::bm25::sift_dir_corpus_stats(idx.as_ptr(), &mut nd, &mut dl, &mut sb);
        CorpusStats { docs: nd, length: dl, bytes: sb, valid: ok }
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
pg_function!(safe sift_table(oid: u64) -> bool => unsafe { bm25a_relid_is_sift_table(oid as u32) });
pub(super) fn append_target(
    targets: *mut sift_abi::PgList,
    expr: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgList, SiftError> {
    pg_try(|| unsafe {
        let len = list_len(targets);
        if tlist_member(expr.cast(), targets).is_null() {
            lappend(list_copy(targets), makeTargetEntry(expr.cast(), (len + 1) as i16, ptr::null_mut(), true).cast())
        } else {
            targets
        }
    })
}
pub(super) fn score_in_merge_returning() -> SiftError {
    PgError::new(SqlState::FEATURE_NOT_SUPPORTED, "sift.score() is not available in the RETURNING of MERGE")
        .hint("Select the score in a subquery or a WITH query of the statement, and change the rows it returns by key.")
        .into()
}
pub(super) fn best_score_of_partitions() -> SiftError {
    PgError::new(SqlState::FEATURE_NOT_SUPPORTED, "sift.max_score() is not available through a partitioned table")
        .hint("Call it on one partition, or use sift.score().")
        .into()
}
/// The error of a query for the best score of `relid`, which has rows that the role may not see.
pub(super) fn best_score_with_hidden_rows(relid: u32) -> Result<SiftError, SiftError> {
    let name = pg_try(|| unsafe { get_rel_name(relid) })?;
    // SAFETY: the name is null or lives in the context of the planner.
    let name = String::from_utf8_lossy(unsafe { crate::guard::opt_cstr_bytes(name) });
    let name = if name.is_empty() { "(unknown)" } else { &*name };
    let subject = format!("sift.max_score() is not available on \"{name}\"");
    let message = format!("{subject} while row-level security or a security barrier view applies");
    Ok(PgError::new(SqlState::FEATURE_NOT_SUPPORTED, message)
        .detail("It is the best score of all the matches, the rows that the policy hides included.")
        .hint("Use sift.score(), which is that of a row the role may see.")
        .into())
}
pub(super) fn touches_sift(root: *mut sift_abi::HostPlannerInfo) -> Result<bool, SiftError> {
    pg_try(|| crate::bm25::sift_query_touches_sift(root))
}
pg_function!(publish_fallback(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo) -> () =>
    crate::index_access::fallback::sift_fallback_publish(root, rel));
pg_function!(finish_tlist(plan: *mut sift_abi::PgNode) -> () => crate::bm25::sift_agg_window_finish_tlist(plan.cast()));
