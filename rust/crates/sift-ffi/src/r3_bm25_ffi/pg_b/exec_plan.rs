//! Rust interception for BM25 planner leaf ops (`op 20..=25`), calling verified
//! PostgreSQL server symbols and Rust `sift-ffi` functions directly under `SIFT_HOST_TRY`.
//!
//! Replaces ~400 C LOC formerly in `src/host_pg/bm25_pg_b_plan_{a,b}.c`.

use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;

use crate::r3_bm25_ffi::eval_api::{CSiftEstimate, CSiftQuerySrc};
use crate::r3_bm25_ffi::pg_a::host_a::bm25a_ereport_try;
use crate::r3_bm25_ffi::pg_b::Bm25PgCall;
use crate::r3_bm25_ffi::pg_b::pg_syms::{
    ACCESS_SHARE_LOCK, add_partial_path, add_path, adjust_appendrel_attrs_multilevel,
    bms_add_member, bms_is_member, bms_is_subset, bms_membership, bms_next_member, bms_overlap,
    bms_singleton_member, clamp_row_est, clause_selectivity, clauselist_selectivity,
    compute_parallel_worker, contain_leaked_vars, contain_subplans, contain_var_clause,
    contain_volatile_functions, copyObjectImpl, deconstruct_array, equal, estimate_array_length,
    estimate_num_groups, exprType, extract_actual_clauses, get_atttypetypmodcoll, get_commutator,
    get_element_type, get_func_name, get_func_namespace, get_namespace_oid, get_negator,
    get_op_opfamily_strategy, get_opclass_family, get_opfamily_member, get_rel_name,
    get_tablespace_page_costs, get_typlenbyval, index_close, index_open, lappend, lappend_oid,
    list_append_unique, list_concat, list_concat_copy, list_concat_unique, list_copy,
    list_copy_head, list_delete_ptr, list_member, list_truncate, make_opclause, makeConst,
    makeTargetEntry, makeVar, palloc0, pg_detoast_datum_packed, pg_try, pull_var_clause,
    pull_varnos, restriction_is_securely_promotable, set_opfuncid, sift_agg_semi_paths,
    sift_attr_datum, sift_relid_is_sift_table, strip_implicit_coercions, tlist_member,
    GetDefaultOpClass,
};
use crate::r3_bm25_ffi::pg_b::plan_ast::{
    BOOLOID, BTREE_AM_OID, BTEQUAL_STRAT, FLOAT8OID, INT4OID, INT8OID, NT_ARRAYEXPR, NT_CONST,
    NT_VAR, OIDOID, list_len, list_nth, node_inspect,
};
use crate::r3_bm25_ffi::pg_misc_api::sift_estimate_cached_src;

const BMS_SINGLETON: c_int = 1;
const JOIN_INNER: c_int = 0;
const JOIN_UNIQUE_INNER: c_int = 6;
const JOIN_UNIQUE_OUTER: c_int = 5;

pub(crate) fn try_plan_op(op: i32, c: &mut Bm25PgCall) -> Option<Result<(), SiftError>> {
    let sub = c.i[0];
    let k = c.i[1];
    match (op, sub) {
        (20, 1) if (4..=15).contains(&k) => Some(pg_try(|| unsafe {
            match k {
                4 => c.p[0] = lappend(c.p[0], c.p[1]),
                5 => c.p[0] = lappend_oid(c.p[0], c.u[0] as u32),
                6 => c.p[0] = list_append_unique(c.p[0], c.p[1]),
                7 => c.p[0] = list_concat(c.p[0], c.p[1]),
                8 => c.p[0] = list_concat_unique(c.p[0], c.p[1]),
                9 => c.b[0] = list_member(c.p[0], c.p[1]),
                10 => c.p[0] = list_delete_ptr(c.p[0], c.p[1]),
                11 => c.p[0] = list_copy(c.p[0]),
                12 => c.p[0] = list_copy_head(c.p[0], c.i[2] as c_int),
                13 => c.p[0] = list_truncate(c.p[0], c.i[2] as c_int),
                14 => c.p[0] = copyObjectImpl(c.p[0]),
                15 => c.b[0] = equal(c.p[0], c.p[1]),
                _ => {}
            }
        })),
        (20, 2) if (0..=7).contains(&k) => Some(pg_try(|| unsafe {
            match k {
                0 => c.b[0] = bms_is_member(c.i[2] as c_int, c.p[0]),
                1 => c.b[0] = bms_is_subset(c.p[0], c.p[1]),
                2 => c.b[0] = bms_overlap(c.p[0], c.p[1]),
                3 => c.p[0] = bms_add_member(c.p[0], c.i[2] as c_int),
                4 => c.i[2] = i64::from(bms_membership(c.p[0]) == BMS_SINGLETON),
                5 => c.i[2] = i64::from(bms_singleton_member(c.p[0])),
                6 => c.i[3] = i64::from(bms_next_member(c.p[0], c.i[2] as c_int)),
                7 => c.b[0] = c.p[0].is_null() || bms_membership(c.p[0]) == 0,
                _ => {}
            }
        })),
        (20, 3) if matches!(k, 0..=4 | 6 | 7) => Some(pg_try(|| unsafe {
            match k {
                0 => c.p[0] = makeConst(INT8OID, -1, 0, 8, c.i[2] as usize, false, true),
                1 => c.p[0] = makeConst(INT4OID, -1, 0, 4, (c.i[2] as i32) as usize, false, true),
                2 => c.p[0] = makeConst(OIDOID, -1, 0, 4, (c.u[0] as u32) as usize, false, true),
                3 => c.p[0] = makeConst(BOOLOID, -1, 0, 1, usize::from(c.b[0]), false, true),
                4 => c.p[0] = makeConst(FLOAT8OID, -1, 0, 8, c.f[0].to_bits() as usize, false, true),
                6 => c.p[0] = crate::agg_pwt_ffi::inline_helpers::sift_strip_relabel(c.p[0]),
                7 => c.p[0] = strip_implicit_coercions(c.p[0]),
                _ => {}
            }
        })),
        (20, 4) if matches!(k, 3..=7 | 9..=12) => Some(pg_try(|| unsafe {
            match k {
                3 => {
                    let oc = GetDefaultOpClass(c.u[1] as u32, BTREE_AM_OID);
                    c.b[0] = oc != 0;
                    if c.b[0] {
                        let fam = get_opclass_family(oc);
                        let st = get_op_opfamily_strategy(c.u[0] as u32, fam);
                        let neg = if st == 0 { get_negator(c.u[0] as u32) } else { 0 };
                        c.i[2] = i64::from(st);
                        c.b[1] = neg != 0 && get_op_opfamily_strategy(neg, fam) == BTEQUAL_STRAT;
                    }
                }
                4 => c.u[1] = u64::from(get_element_type(c.u[0] as u32)),
                5 => c.i[2] = sift_attr_datum(c.u[0] as u32, c.u[1] as usize),
                6 => {
                    let mut set: *mut i64 = ptr::null_mut();
                    let mut any_null = false;
                    c.i[2] = i64::from(crate::r3_bm25_ffi::pg_a::doc::sift_attr_array_set(
                        c.u[0],
                        65536,
                        &mut set,
                        &mut any_null,
                    ));
                    c.p[0] = set.cast();
                    c.b[0] = any_null;
                }
                7 => c.b[0] = contain_volatile_functions(c.p[0]),
                9 => {
                    c.u[3] = u64::from(get_opfamily_member(
                        c.u[0] as u32,
                        c.u[1] as u32,
                        c.u[2] as u32,
                        c.i[2] as i16,
                    ))
                }
                10 => c.u[1] = u64::from(get_commutator(c.u[0] as u32)),
                11 => {
                    c.u[2] = u64::from(get_opclass_family(GetDefaultOpClass(
                        c.u[0] as u32,
                        c.u[1] as u32,
                    )))
                }
                12 => c.i[2] = i64::from(get_op_opfamily_strategy(c.u[0] as u32, c.u[1] as u32)),
                _ => {}
            }
        })),
        (21, 2) if k == 0 || k == 5 => Some(pg_try(|| unsafe {
            if k == 0 {
                c.f[0] = clauselist_selectivity(c.p[0], c.p[1], c.u[0] as c_int, JOIN_INNER, ptr::null_mut());
            } else {
                c.f[0] = estimate_array_length(c.p[0], c.p[1]);
            }
        })),
        (22, 1 | 2 | 3 | 5 | 7 | 9 | 14 | 15) => Some(pg_try(|| unsafe {
            match sub {
                1 => c.b[0] = restriction_is_securely_promotable(c.p[0], c.p[1]),
                2 => c.b[0] = crate::r3_bm25_ffi::pg_a::funcs::sift_index_serves(c.u[0] as u32, c.u[1] as u32),
                3 => c.b[0] = contain_var_clause(c.p[0]) || contain_volatile_functions(c.p[0]),
                5 => c.u[0] = u64::from(exprType(c.p[0])),
                7 => c.b[0] = contain_leaked_vars(c.p[0]),
                9 => {
                    c.b[0] = contain_var_clause(c.p[0])
                        || contain_volatile_functions(c.p[0])
                        || contain_subplans(c.p[0])
                }
                14 => c.p[2] = pull_varnos(c.p[0], c.p[1]),
                15 => c.b[0] = contain_volatile_functions(c.p[0]) || contain_subplans(c.p[0]),
                _ => {}
            }
        })),
        (23, 0) => Some(exec_estimate_src(c)),
        (23, 5) => Some(exec_any_query_list(c)),
        (23, 2 | 9 | 12 | 14 | 15 | 16) => Some(pg_try(|| unsafe {
            match sub {
                2 => {
                    let idx = index_open(c.u[0] as u32, ACCESS_SHARE_LOCK);
                    let (mut nd, mut dl, mut sb) = (0u64, 0u64, 0u64);
                    let ok = crate::r3_f1_ct_ffi::f1_store_entry_ffi::sift_dir_corpus_stats(
                        idx, &mut nd, &mut dl, &mut sb,
                    );
                    index_close(idx, ACCESS_SHARE_LOCK);
                    c.u[1] = nd;
                    c.u[2] = dl;
                    c.u[3] = sb;
                    c.b[0] = ok;
                }
                9 => c.f[0] = crate::r3_core_ffi::parbuild::sift_par_divisor(c.i[1] as c_int),
                12 => {
                    if c.b[0] {
                        add_partial_path(c.p[0], c.p[1]);
                    } else {
                        add_path(c.p[0], c.p[1]);
                    }
                }
                14 => {
                    c.f[0] = clamp_row_est(estimate_num_groups(
                        c.p[0],
                        c.p[1],
                        c.f[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ))
                }
                15 => c.p[1] = extract_actual_clauses(c.p[0], false),
                16 => c.b[0] = sift_relid_is_sift_table(c.u[0] as u32),
                _ => {}
            }
        })),
        (24, 0) => {
            let len = match crate::r3_bm25_ffi::pg_b::plan_ast::list_len(c.p[0]) {
                Ok(n) => n,
                Err(e) => return Some(Err(e)),
            };
            Some(pg_try(|| unsafe {
                let tl = c.p[0];
                if tlist_member(c.p[1], tl).is_null() {
                    c.p[0] = lappend(
                        list_copy(tl),
                        makeTargetEntry(c.p[1], (len + 1) as i16, ptr::null_mut(), true),
                    );
                }
            }))
        }
        (25, 4) => Some(exec_score_err(c)),
        (25, 5 | 7 | 13) => Some(pg_try(|| unsafe {
            match sub {
                5 => c.b[0] = crate::tbc_rest_ffi::agg_join_ffi::exports::sift_query_touches_sift(c.p[0]),
                7 => crate::r3_bm25_ffi::pg_a::fallback::sift_fallback_publish(c.p[0], c.p[1]),
                13 => crate::r3_apv_ffi::core_a::misc::sift_agg_window_finish_tlist(c.p[0]),
                _ => {}
            }
        })),
        _ => None,
    }
}

fn exec_any_query_list(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let qs = c.p[0];
    let n = list_len(qs)?;
    let mut any = false;
    for i in 0..n {
        let q = list_nth(qs, i)?;
        let elem = pg_try(|| unsafe { get_element_type(exprType(q)) })?;
        if elem != 0 {
            any = true;
            break;
        }
    }
    c.b[0] = any;
    Ok(())
}

fn exec_estimate_src(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let qs = c.p[0];
    let nq = list_len(qs)?;
    let idx_oid = c.u[0] as u32;
    let spc_oid = c.u[1] as u32;
    let srcs: *mut CSiftQuerySrc =
        pg_try(|| unsafe { palloc0(nq.max(1) * size_of::<CSiftQuerySrc>()).cast() })?;
    let mut ok = true;
    for i in 0..nq {
        let raw = list_nth(qs, i)?;
        let arg = pg_try(|| unsafe { crate::agg_pwt_ffi::inline_helpers::sift_strip_relabel(raw) })?;
        let ni = node_inspect(arg)?;
        if ni.i[1] != NT_CONST || ni.b[0] {
            ok = false;
            break;
        }
        let val = ni.u[1] as usize;
        let is_arr = pg_try(|| unsafe { get_element_type(exprType(arg)) != 0 })?;
        if is_arr {
            let cnt = pg_try(|| unsafe {
                let arr = pg_detoast_datum_packed(val as *mut c_void);
                let mut el: *mut usize = ptr::null_mut();
                let mut nl: *mut bool = ptr::null_mut();
                let mut n = 0 as c_int;
                deconstruct_array(arr, 25, -1, false, b'i' as i8, &mut el, &mut nl, &mut n);
                let texts = palloc0((n.max(1) as usize) * size_of::<*mut c_void>()).cast::<*mut c_void>();
                let mut nt = 0 as c_int;
                for j in 0..(n.max(0) as usize) {
                    if !*nl.add(j) {
                        *texts.add(nt as usize) = pg_detoast_datum_packed((*el.add(j)) as *mut c_void);
                        nt += 1;
                    }
                }
                *srcs.add(i) = CSiftQuerySrc { texts, ntexts: nt, any: true };
                nt
            })?;
            if cnt == 0 {
                ok = false;
                break;
            }
        } else {
            pg_try(|| unsafe {
                let texts = palloc0(size_of::<*mut c_void>()).cast::<*mut c_void>();
                *texts = pg_detoast_datum_packed(val as *mut c_void);
                *srcs.add(i) = CSiftQuerySrc { texts, ntexts: 1, any: false };
            })?;
        }
    }
    c.b[0] = ok;
    if ok {
        pg_try(|| unsafe {
            let mut est = CSiftEstimate::default();
            let (mut rc, mut sc) = (0.0f64, 0.0f64);
            let idx = index_open(idx_oid, ACCESS_SHARE_LOCK);
            sift_estimate_cached_src(idx, srcs, nq as c_int, &mut est);
            index_close(idx, ACCESS_SHARE_LOCK);
            get_tablespace_page_costs(spc_oid, &mut rc, &mut sc);
            *c = Bm25PgCall::zeroed();
            c.u[2] = (sc * 1e6) as u64;
            c.u[3] = (est.docs * 1e6) as u64;
            c.f[0] = est.terms;
            c.f[1] = est.range_terms;
            c.f[2] = est.postings;
            c.f[3] = rc;
            c.b[0] = true;
        })?;
    }
    Ok(())
}

fn exec_score_err(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let kind = c.i[1];
    if kind == 0 {
        return crate::guard::host_try(|eb| unsafe {
            bm25a_ereport_try(
                1,
                c"sift.score() is not available in the RETURNING of MERGE".as_ptr(),
                ptr::null(),
                c"Select the score in a subquery or a WITH query of the statement, and change the rows it returns by key.".as_ptr(),
                eb,
            )
        });
    } else if kind == 1 {
        return crate::guard::host_try(|eb| unsafe {
            bm25a_ereport_try(
                1,
                c"sift.max_score() is not available through a partitioned table".as_ptr(),
                ptr::null(),
                c"Call it on one partition, or use sift.score().".as_ptr(),
                eb,
            )
        });
    }
    let relid = c.u[0] as u32;
    let rname = pg_try(|| unsafe { get_rel_name(relid) })?;
    let name_s = if rname.is_null() {
        "(unknown)"
    } else {
        unsafe { CStr::from_ptr(rname) }.to_str().unwrap_or("(unknown)")
    };
    let msg = std::ffi::CString::new(format!(
        "sift.max_score() is not available on \"{name_s}\" while row-level security or a security barrier view applies"
    ))
    .unwrap_or_default();
    crate::guard::host_try(|eb| unsafe {
        bm25a_ereport_try(
            1,
            msg.as_ptr(),
            c"It is the best score of all the matches, the rows that the policy hides included.".as_ptr(),
            c"Use sift.score(), which is that of a row the role may see.".as_ptr(),
            eb,
        )
    })
}

pub(crate) fn _keep_imports() {
    let _ = (
        adjust_appendrel_attrs_multilevel as usize,
        sift_agg_semi_paths as usize,
        clause_selectivity as usize,
        compute_parallel_worker as usize,
        get_atttypetypmodcoll as usize,
        get_func_name as usize,
        get_func_namespace as usize,
        get_namespace_oid as usize,
        get_typlenbyval as usize,
        list_concat_copy as usize,
        make_opclause as usize,
        makeVar as usize,
        pull_var_clause as usize,
        set_opfuncid as usize,
        NT_ARRAYEXPR,
        NT_VAR,
        JOIN_UNIQUE_INNER,
        JOIN_UNIQUE_OUTER,
    );
}
