//! PlanCustomPath & CustomExecMethods for Sift Join Key Aggregate.

use crate::plan::host::join as join_host;
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_cost::join_push::{PushKeyCollector, push_scan_chunk_plan};
use sift_host::SiftError;

use crate::hooks::child_resno;
use crate::hooks::sift_agg_explain_scan_stats;
use crate::hooks::{sift_mem_end, sift_mem_init_sub, sift_mem_used};
use crate::plan::abi::scope::CSiftScopeWeights;
use crate::plan::abi::star::{SAGG_J_INNER_EQUI, SAGG_J_SEMI_EQUI};
use crate::plan::join::lookup_found::explain_lookup_reads;
use crate::plan::join::pg::list_append;
use crate::plan::join::pg::list_copy;
use crate::plan::join::pg::list_len;
use crate::plan::join::pg::list_make_ptrs;
use crate::plan::join::pg::list_nth;
use crate::plan::join::pg::mcxt_delete;
use crate::plan::join::pg::mcxt_reset;
use crate::plan::join::pg::p_u64;
use crate::plan::join::pg::pc_u64;
use crate::plan::join::pg::pg_copy_object;
use crate::plan::join::pg::pg_drop_owned_slot;
use crate::plan::join::pg::pg_own_box;
use crate::plan::join::pg::pg_var_info;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::u64_pm;
use crate::plan::scope::route_cache::CSiftAggScopeRoute;
use sift_pg_agg_abi::acc::CSiftAggCol;
use sift_pg_agg_abi::agg::{CSiftAggExplainStats, CSiftAggScanStats, CSiftAggSpec};
use sift_pg_base::abi::engine::CMemTracker;

use crate::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;

// ---- PlanCustomPath & CustomExecMethods for Sift Join Key Aggregate ----

pub fn push_plan_path(
    root: u64,
    _rel: u64,
    best: u64,
    tlist: u64,
    _clauses: u64,
    custom_plans: u64,
) -> Result<u64, SiftError> {
    let bp = join_host::ext::tail::custom_path(best)?;
    let cpriv = bp[2];
    let flags = bp[3];
    let spec_pack = list_nth(cpriv, 0)?;
    let scan_tlist = list_nth(cpriv, 1)?;
    let having = list_nth(cpriv, 2)?;
    let join = list_nth(cpriv, 3)?;
    let spec_ptr = join_host::ext::plain_var(spec_pack, 0, 7)?[0];
    let dim_var = list_nth(join, 1)?;
    let child_plan = list_nth(custom_plans, 0)?;
    let child_tl = join_host::structs::tail::plan(child_plan)?[1];
    let resno = child_resno(child_tl, dim_var)?;
    if resno == 0 {
        return Err(SiftError::Invariant {
            msg: "sift: the small side of the join does not give its join column".into(),
        });
    }
    let rw_tl = join_host::ext::rewrite(tlist, 0, 0, &[])?[0];
    let rw_qual = join_host::ext::rewrite(having, 0, 1, &[])?[0];
    let dv = pg_var_info(dim_var)?;
    let join_meta = list_make_ptrs(&[
        list_nth(join, 0)?,
        join_host::make_value(resno as i64 as u64, 0, 2, &[])?[0],
        join_host::make_value(u64::from(dv.2), 0, 2, &[])?[0],
    ])?;
    let cs_priv = list_make_ptrs(&[spec_pack, join_meta, list_nth(join, 2)?])?;
    let mut custom_exprs = 0u64;
    join_host::ext::tail::pg_expression(spec_ptr, u64_pm(&raw mut custom_exprs), 2, &[])?[0];
    let plan = join_host::complex::tail::cost(
        0,
        3,
        6,
        &[
            rw_tl,
            rw_qual,
            flags,
            custom_plans,
            scan_tlist,
            cs_priv,
            custom_exprs,
        ],
    )?[0];
    // SAFETY: `spec_ptr` was unpacked by `sift_agg_spec_unpack`.
    let sp = unsafe { &*pc_u64::<CSiftAggSpec>(spec_ptr) };
    join_host::complex::tail::range_table(root, u64::from(sp.relid), 2, &[])?[0];
    if !sp.route.is_null() {
        // SAFETY: `sp.route` is a valid `CSiftAggScopeRoute*`.
        let summary_oid = unsafe { (*sp.route.cast::<CSiftAggScopeRoute>()).summary_oid };
        if summary_oid != 0 {
            join_host::complex::tail::range_table(root, u64::from(summary_oid), 2, &[])?[0];
        }
    }
    Ok(plan)
}

struct PushState {
    own_slot: *mut c_void,
    spec: u64,
    key: u64,
    resno: i32,
    elemtype: u32,
    scope_key: u64,
    ops: u64,
    heap: u64,
    index: u64,
    gcx: u64,
    group: u64,
    order: u64,
    stats: CSiftAggScanStats,
    nvalues: i32,
    ran: bool,
    semi: bool,
}

fn push_state_ptr(node: u64) -> Result<*mut PushState, SiftError> {
    let raw = join_host::structs::tail::update_state(node, 0, 0)?[2];
    if raw == 0 {
        return Err(SiftError::Invariant {
            msg: "sift: missing PushState".into(),
        });
    }
    Ok(p_u64::<PushState>(raw))
}

fn push_begin(node: u64, estate: u64, eflags: c_int) -> Result<(), SiftError> {
    let cs = join_host::structs::tail::plan_state(node)?[1];
    let cs80 = join_host::structs::tail::scan(cs)?;
    let custom_plans = cs80[2];
    let cpriv = cs80[3];
    let e86 = join_host::structs::tail::executor(estate, 0)?;
    let qcx = e86[0];
    let snap = e86[1];
    let param_info = e86[2];

    let spec = join_host::ext::plain_var(list_nth(cpriv, 0)?, param_info, 7)?[0];
    join_host::ext::tail::result(spec, node, 5, &[])?[0];
    let join = list_nth(cpriv, 1)?;
    let key = list_nth(join, 0)?;
    let resno = join_host::make_value(list_nth(join, 1)?, 0, 3, &[])?[0] as i64 as i32;
    let elemtype = join_host::make_value(list_nth(join, 2)?, 0, 3, &[])?[0] as u32;
    let semi = join_host::make_value(list_nth(cpriv, 2)?, 1, 3, &[])?[0] != 0;

    // SAFETY: `spec` was unpacked by `sift_agg_spec_unpack`.
    let (relid, is_table, route_keys) = unsafe {
        let sp = &*pc_u64::<CSiftAggSpec>(spec);
        let rk = if !sp.route.is_null() {
            (*sp.route.cast::<CSiftAggScopeRoute>()).keys as usize as u64
        } else {
            0
        };
        (sp.relid, sp.is_table, rk)
    };
    let scope_key = if route_keys != 0 {
        join_host::execute_node(route_keys, node, 2, &[])?[0]
    } else {
        0
    };
    let ops = join_host::complex::tail::lookup(u64::from(relid), u64::from(is_table), 7, &[1])?[0];
    let index = if is_table {
        0
    } else {
        join_host::open_relation(u64::from(relid), 1, 0)?[0]
    };
    let heap_oid = if is_table {
        u64::from(relid)
    } else {
        join_host::structs::tail::relation_info(index)?[2]
    };
    let heap = join_host::open_relation(heap_oid, 0, 0)?[0];
    if (eflags & EXEC_FLAG_EXPLAIN_ONLY) == 0 {
        join_host::ext::tail::source(
            if is_table { heap } else { index },
            u64::from(is_table),
            0,
            &[snap],
        )?[0];
    }
    let mut cps = 0u64;
    let ncp = list_len(custom_plans)?;
    for i in 0..ncp {
        let child = list_nth(custom_plans, i)?;
        let ps = join_host::execute_node(child, estate, 0, &[eflags as i64 as u64])?[0];
        cps = list_append(cps, ps)?;
    }
    join_host::structs::tail::update_state(node, cps, 1)?[0];

    // SAFETY: `CSiftAggScanStats` is a C POD struct zero-initialized here.
    let stats: CSiftAggScanStats = unsafe { core::mem::zeroed() };
    let (raw, own_slot) = pg_own_box(
        qcx,
        PushState {
            own_slot: ptr::null_mut(),
            spec,
            key,
            resno,
            elemtype,
            scope_key,
            ops,
            heap,
            index,
            gcx: 0,
            group: 0,
            order: 0,
            stats,
            nvalues: 0,
            ran: false,
            semi,
        },
    )?;
    // SAFETY: `raw` is freshly created by `pg_own_box`.
    unsafe { (*raw).own_slot = own_slot };
    join_host::structs::tail::update_state(node, u64_pm(raw), 2)?[0];
    Ok(())
}

fn small_side(
    node: u64,
    st: &PushState,
    mt: &mut CMemTracker,
    budget: u64,
) -> Result<(u64, i32, u64), SiftError> {
    let cps = join_host::structs::tail::update_state(node, 0, 0)?[1];
    let child = list_nth(cps, 0)?;
    let mut coll = PushKeyCollector::new(budget);
    join_host::ext::tail::explain_join(0, 0, 8, &[])?[0];
    loop {
        let s = join_host::complex::tail::execute(child, 0, 0, &[])?;
        join_host::ext::tail::count(0)?[0];
        if s[1] != 0 {
            break;
        }
        let g = join_host::complex::tail::execute(s[0], st.resno as u64, 2, &[])?;
        if g[1] == 0 {
            let k = join_host::ext::rewrite(u64::from(st.elemtype), g[0], 3, &[])?[0] as i64;
            if !coll.insert(k) {
                return Err(SiftError::Limit {
                    msg: "the join keys of the small side of a push exceed half of hash memory"
                        .into(),
                    detail: String::new(),
                    hint: "Raise work_mem or hash_mem_multiplier.".into(),
                });
            }
        }
    }
    let (vals, used) = coll.finish();
    let n = vals.len() as i32;
    let v = if n > 0 {
        let bytes = (n as usize) * size_of::<i64>();
        let dst =
            join_host::ext::tail::route(u64_pm(mt), u64_pm(mt.root_cx), 4, &[bytes as u64])?[0];
        // SAFETY: `dst` has `n` writable `i64` elements from `sift_mem_alloc`.
        unsafe { ptr::copy_nonoverlapping(vals.as_ptr(), p_u64::<i64>(dst), n as usize) };
        dst
    } else {
        0
    };
    Ok((v, n, used))
}

fn push_scan(
    node: u64,
    st: &mut PushState,
    estate: u64,
    mt: &mut CMemTracker,
    v: u64,
    n: i32,
    array: bool,
) -> Result<(), SiftError> {
    let fvar = join_host::expression_args(st.key, 6)?[0];
    let fv = pg_var_info(fvar)?;
    // SAFETY: `CSiftScopeWeights` is a C POD struct zero-initialized before setting fields.
    let mut weights: CSiftScopeWeights = unsafe { core::mem::zeroed() };
    weights.col = CSiftAggCol {
        attno: i32::from(fv.1),
        typid: fv.2,
        // SAFETY: remaining `CSiftAggCol` fields are zero-initialized.
        ..unsafe { core::mem::zeroed() }
    };
    weights.sorted = pc_u64::<i64>(v);
    weights.nsorted = n.max(0) as u32;
    weights.byval = true;

    // SAFETY: `st.spec` is a valid `CSiftAggSpec*`.
    let mut spec: CSiftAggSpec = unsafe { *pc_u64::<CSiftAggSpec>(st.spec) };
    if array {
        let q = pg_copy_object(st.key)?;
        let n_us = n.max(0) as usize;
        let mut datums: Vec<u64> = Vec::with_capacity(n_us);
        for i in 0..n_us {
            // SAFETY: `v` points to `n_us` valid `i64` elements.
            let val = unsafe { *pc_u64::<i64>(v).add(i) };
            datums.push(join_host::ext::rewrite(u64::from(st.elemtype), val as u64, 4, &[])?[0]);
        }
        let ty = join_host::complex::type_info(u64::from(st.elemtype), 0, 0, &[])?;
        let ids = join_host::memory(
            u64_pm(datums.as_mut_ptr()),
            n as u64,
            1,
            &[u64::from(st.elemtype), ty[0], ty[1], ty[2]],
        )?[0];
        let arr_ty = join_host::complex::type_info(u64::from(st.elemtype), 0, 4, &[])?[0];
        let cnode = join_host::make_value(arr_ty, 0, 1, &[(-1i32) as i64 as u64, ids, 0, 0])?[0];
        join_host::update_expression(q, cnode, 1)?[0];
        let iql = list_append(list_copy(u64_pm(spec.indexqual))?, q)?;
        spec.indexqual = p_u64(iql);
    } else {
        spec.scope_weights = (&raw const weights).cast();
    }
    join_host::ext::tail::explain_join(u64_pm(mt), 0, 7, &[])?[0];
    let ecxt = join_host::structs::tail::plan_state(node)?[3];
    let snap = join_host::structs::tail::executor(estate, 0)?[1];
    if spec.is_table {
        join_host::complex::tail::lookup(
            st.ops,
            3,
            8,
            &[
                u64_pm(&raw mut spec),
                st.heap,
                ecxt,
                st.group,
                snap,
                u64_pm(&raw mut st.stats),
            ],
        )?[0];
    } else {
        join_host::complex::tail::lookup(
            st.ops,
            4,
            8,
            &[
                u64_pm(&raw mut spec),
                node,
                ecxt,
                st.index,
                st.group,
                st.heap,
                snap,
                u64_pm(&raw mut st.stats),
            ],
        )?[0];
    }
    Ok(())
}

fn push_run(node: u64, st: &mut PushState, estate: u64) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let e86 = join_host::structs::tail::executor(estate, 0)?;
        let qcx = e86[0];
        let snap = e86[1];
        let old = join_host::memory(qcx, 0, 2, &[])?[0];
        let slot = join_host::structs::tail::update_state(node, 0, 0)?[0];
        let desc = join_host::complex::tail::execute(slot, 0, 3, &[])?[2];
        let budgets = join_host::ext::budgets(0)?;
        let budget = budgets[0] / 2;
        let work_budget = budgets[1];

        st.gcx = join_host::memory(qcx, u64_p(c"sift agg push groups".as_ptr()), 3, &[1])?[0];
        st.ran = true;

        let (route_ptr, is_unnest) = {
            let sp = &*pc_u64::<CSiftAggSpec>(st.spec);
            let unnest = !sp.ext.is_null() && (*sp.ext).unnest;
            (sp.route.cast::<CSiftAggScopeRoute>(), unnest)
        };
        if !route_ptr.is_null() && st.scope_key != 0 {
            let (has_keys, summary_oid, ord) = {
                let r = &*route_ptr;
                (!r.keys.is_null(), r.summary_oid, r.ord)
            };
            if has_keys {
                let ecxt = join_host::structs::tail::plan_state(node)?[3];
                let router = join_host::ext::tail::route(
                    st.ops,
                    st.index,
                    0,
                    &[
                        u64::from(summary_oid),
                        ord as i64 as u64,
                        st.scope_key,
                        ecxt,
                        snap,
                        st.gcx,
                    ],
                )?[0];

                (*route_ptr).router = pc_u64(router);

                if router != 0 {
                    let (kept_p, total_p) = (
                        u64_pm(&raw mut (*route_ptr).kept),
                        u64_pm(&raw mut (*route_ptr).total),
                    );
                    join_host::complex::tail::lookup(st.ops, 2, 8, &[router, kept_p, total_p])?[0];
                }
            }
        }

        let keys_cx = join_host::memory(qcx, u64_p(c"sift agg push keys".as_ptr()), 3, &[1])?[0];
        let mut mt: CMemTracker = core::mem::zeroed();

        sift_mem_init_sub(
            &raw mut mt,
            c"agg_lookup".as_ptr(),
            p_u64(keys_cx),
            true,
            budget as usize,
        );

        let res = (|| -> Result<(), SiftError> {
            let (v, n, used_keys) = small_side(node, st, &mut mt, budget)?;
            let mt_used = sift_mem_used(&raw mut mt) as u64;
            let (use_array, chunk) =
                push_scan_chunk_plan(n, budget, mt_used.max(used_keys), work_budget, is_unnest);
            st.nvalues = n;
            st.group = join_host::ext::group(st.spec, st.gcx, 0, &[1, desc, budget])?[0];
            let chunk_cx = join_host::memory(
                u64_pm(mt.root_cx),
                u64_p(c"sift agg push chunk".as_ptr()),
                3,
                &[1],
            )?[0];
            join_host::memory(chunk_cx, 0, 2, &[])?[0];
            if !use_array {
                push_scan(node, st, estate, &mut mt, v, n, false)?;
            } else {
                let mut from = 0i32;
                while from < n {
                    join_host::ext::tail::count(0)?[0];
                    mcxt_reset(chunk_cx)?;
                    let take = chunk.min(n - from);
                    let slice_ptr = v + (from as u64) * (size_of::<i64>() as u64);
                    push_scan(node, st, estate, &mut mt, slice_ptr, take, true)?;
                    from += chunk;
                }
            }
            Ok(())
        })();

        let _ = join_host::memory(qcx, 0, 2, &[]).map(|v| v[0]);
        sift_mem_end(&raw mut mt);
        if res.is_ok() {
            join_host::ext::tail::result(st.group, 0, 2, &[])?[0];
        }
        let _ = join_host::memory(old, 0, 2, &[]).map(|v| v[0]);
        res
    }
}

pub fn cb_push_group_next(ctx: *mut c_void, slot: u64) -> Result<u64, SiftError> {
    // SAFETY: `ctx` is a valid `*mut PushState`.
    let st = unsafe { &*ctx.cast::<PushState>() };
    let s3 = join_host::complex::tail::execute(slot, 0, 3, &[])?;
    join_host::ext::group(st.group, s3[0], 1, &[s3[1]]).map(|v| v[0])
}

fn push_next(node: u64) -> Result<u64, SiftError> {
    let st_ptr = push_state_ptr(node)?;
    // SAFETY: `st_ptr` is a live boxed `PushState` owned by `es_query_cxt`.
    let st = unsafe { &mut *st_ptr };
    let slot = join_host::structs::tail::update_state(node, 0, 0)?[0];
    let ps82 = join_host::structs::tail::plan_state(node)?;
    let estate = ps82[2];
    let ecxt = ps82[3];
    if !st.ran {
        push_run(node, st, estate)?;
    }
    // SAFETY: `st.spec` is a valid `CSiftAggSpec*`.
    let nord = unsafe { (*pc_u64::<CSiftAggSpec>(st.spec)).nord };
    if nord > 0 && st.order == 0 {
        st.order = join_host::ext::group(st.gcx, st.spec, 2, &[slot, u64_pm(st)])?[0];
    }
    join_host::finish_slot(slot, 0, 1, &[])?[0];
    let per_tup = join_host::executor_state(ecxt, 0, 2)?[0];
    join_host::memory(per_tup, 0, 2, &[])?[0];
    let has_row = if st.order != 0 {
        join_host::ext::group(st.order, slot, 3, &[])?[0] != 0
    } else {
        cb_push_group_next(core::ptr::from_mut(st).cast(), slot)? != 0
    };
    if !has_row {
        return Ok(0);
    }
    join_host::slot(slot, 0, 1).map(|v| v[0])
}

fn push_release(st: &mut PushState) -> Result<(), SiftError> {
    if st.order != 0 {
        join_host::ext::tail::result(st.order, 0, 4, &[])?[0];
        st.order = 0;
    }
    if st.group != 0 {
        join_host::ext::tail::result(st.group, 0, 3, &[])?[0];
        st.group = 0;
    }
    if st.gcx != 0 {
        mcxt_delete(st.gcx)?;
        st.gcx = 0;
    }
    // SAFETY: `st.spec` is valid.
    unsafe {
        let sp = &*pc_u64::<CSiftAggSpec>(st.spec);
        if !sp.route.is_null() {
            (*sp.route.cast::<CSiftAggScopeRoute>()).router = ptr::null();
        }
    }
    Ok(())
}

fn push_end(node: u64) -> Result<(), SiftError> {
    let raw = join_host::structs::tail::update_state(node, 0, 0)?[2];
    if raw == 0 {
        return Ok(());
    }
    let own_slot = {
        // SAFETY: `raw` is a live boxed `PushState` owned by `es_query_cxt`.
        let st = unsafe { &mut *p_u64::<PushState>(raw) };
        push_release(st)?;
        let cps = join_host::structs::tail::update_state(node, 0, 0)?[1];
        let ncp = list_len(cps)?;
        for i in 0..ncp {
            join_host::finish_node(list_nth(cps, i)?, 0, 0, &[])?[0];
        }
        if st.heap != 0 {
            join_host::close_relation(st.heap, 1, 0)?[0];
            st.heap = 0;
        }
        if st.index != 0 {
            join_host::close_relation(st.index, 1, 1)?[0];
            st.index = 0;
        }
        st.own_slot
    };
    join_host::structs::tail::update_state(node, 0, 2)?[0];
    pg_drop_owned_slot(own_slot.cast())
}

fn push_rescan(node: u64) -> Result<(), SiftError> {
    let st_ptr = push_state_ptr(node)?;
    // SAFETY: `st_ptr` is a live boxed `PushState` owned by `es_query_cxt`.
    let st = unsafe { &mut *st_ptr };
    push_release(st)?;
    join_host::ext::tail::result(st.spec, 0, 6, &[])?[0];
    st.ran = false;
    st.nvalues = 0;
    // SAFETY: `CSiftAggScanStats` is POD.
    st.stats = unsafe { core::mem::zeroed() };
    join_host::ext::tail::result(node, 0, 8, &[])?[0];
    Ok(())
}

fn explain_text(es: u64, k: &CStr, v: &CStr) -> Result<(), SiftError> {
    join_host::explain(es, u64_p(k.as_ptr()), 0, &[u64_p(v.as_ptr())])?[0];
    Ok(())
}

fn explain_int(es: u64, k: &CStr, val: i64) -> Result<(), SiftError> {
    join_host::explain(es, u64_p(k.as_ptr()), 2, &[0, val as u64])?[0];
    Ok(())
}

fn push_explain(node: u64, es: u64) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let st_ptr = push_state_ptr(node)?;
        let st = &*st_ptr;
        let (is_table, relid, route_ptr) = {
            let sp = &*pc_u64::<CSiftAggSpec>(st.spec);
            (sp.is_table, sp.relid, sp.route as usize as u64)
        };
        let src_oid =
            join_host::structs::tail::relation_info(if is_table { st.heap } else { st.index })?[0];
        join_host::ext::tail::explain_join(es, src_oid, 0, &[u64::from(is_table)])?[0];
        explain_text(es, c"Join Key Filter", c"Pushed into source scan")?;
        let cps = join_host::structs::tail::update_state(node, 0, 0)?[1];
        let mode = u64::from(if st.semi {
            SAGG_J_SEMI_EQUI
        } else {
            SAGG_J_INNER_EQUI
        });
        join_host::ext::tail::explain_join(cps, mode, 2, &[es])?[0];
        if st.ran {
            explain_int(es, c"Join Key Values Pushed", i64::from(st.nvalues))?;
            explain_int(es, c"Join Key Filters", 1)?;
        }
        join_host::ext::tail::explain_join(st.spec, st.order, 3, &[es])?[0];
        explain_lookup_reads(cps, es)?;
        join_host::ext::tail::explain_join(route_ptr, u64::from(relid), 4, &[es])?[0];
        if join_host::open_relation(es, 0, 3)?[0] != 0 && st.ran {
            let mut ex: CSiftAggExplainStats = core::mem::zeroed();
            sift_agg_explain_scan_stats(&raw const st.stats, &raw mut ex);
            join_host::ext::tail::explain_join(es, u64_p(&raw const ex), 5, &[])?[0];
        }
        Ok(())
    }
}

pub fn push_cscan_exec(op: u32, node: u64, a: u64, b: u64, flags: c_int) -> Result<u64, SiftError> {
    match op {
        1 => {
            push_begin(node, a, flags)?;
            Ok(0)
        }
        2 => push_next(node),
        3 => {
            push_end(node)?;
            Ok(0)
        }
        4 => {
            push_rescan(node)?;
            Ok(0)
        }
        5 => {
            push_explain(node, b)?;
            Ok(0)
        }
        _ => Ok(0),
    }
}
